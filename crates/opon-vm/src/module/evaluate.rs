//! `Evaluate`: running module bodies in order, with top-level await.

use super::{AsyncOrder, Body, Module, ModuleStatus};
use crate::object::{List, Object};
use crate::promise::{PromiseData, PromiseState};
use crate::runtime::{Result, Runtime};
use crate::value::Value;
use opon_syntax::ast::ImportPhase;

fn evaluated(module: Module) -> bool {
    matches!(
        module.status,
        ModuleStatus::EvaluatingAsync | ModuleStatus::Evaluated
    )
}

/// `IsModuleSCCEvaluated`: a member of a cycle is done when all of it is.
fn cycle_evaluated(module: Module) -> bool {
    module.cycle_root.unwrap_or(module).status == ModuleStatus::Evaluated
}

/// `GatherAsynchronousTransitiveDependencies`: what `import defer` has to run
/// early, because it cannot run synchronously later.
pub(super) fn async_dependencies(module: Module) -> Vec<Module> {
    fn gather(module: Module, seen: &mut Vec<Module>, out: &mut Vec<Module>) {
        if module.is_synthetic() || seen.contains(&module) {
            return;
        }
        seen.push(module);
        if module.status == ModuleStatus::Evaluating || cycle_evaluated(module) {
            return;
        }
        if module.has_top_level_await() {
            if !out.contains(&module) {
                out.push(module);
            }
            return;
        }
        for i in 0..module.request_count() {
            if module.phase(i) != ImportPhase::Source {
                gather(module.imported(i), seen, out);
            }
        }
    }
    let mut out = Vec::new();
    gather(module, &mut Vec::new(), &mut out);
    out
}

/// `ReadyForSyncExecution`
fn ready_for_sync(module: Module, seen: &mut Vec<Module>) -> bool {
    if module.is_synthetic() || seen.contains(&module) {
        return true;
    }
    seen.push(module);
    if cycle_evaluated(module) {
        return true;
    }
    module.status == ModuleStatus::Linked
        && !module.has_top_level_await()
        && (0..module.request_count())
            .filter(|&i| module.phase(i) != ImportPhase::Source)
            .all(|i| ready_for_sync(module.imported(i), seen))
}

impl Runtime {
    /// `module.Evaluate()`: a promise for the end of evaluation. The module
    /// must be linked.
    pub fn evaluate_module(&mut self, module: Module) -> Result<Object> {
        self.enter(|rt| rt.evaluate(module))
    }

    fn evaluate(&mut self, mut module: Module) -> Result<Object> {
        if matches!(
            module.status,
            ModuleStatus::New | ModuleStatus::Unlinked | ModuleStatus::Linking
        ) {
            return self.throw_type(&format!("The module '{}' is not linked", module.key));
        }
        if evaluated(module)
            && let Some(root) = module.cycle_root
        {
            module = root;
        }
        if let Some(promise) = module.promise.as_object() {
            return Ok(promise);
        }
        let promise = self.new_promise();
        module.promise = promise.into();
        if module.is_synthetic() {
            let result = self.evaluate_synthetic(module);
            match self.catch(result)? {
                Ok(()) => self.resolve_promise(promise, Value::UNDEFINED),
                Err(error) => self.reject_promise(promise, error),
            }
            return Ok(promise);
        }
        // Everything on the stack is reachable from `module`.
        let mut stack = Vec::new();
        let result = self.evaluate_from(module, &mut stack, 0);
        match self.catch(result)? {
            Ok(_) => {
                if module.status == ModuleStatus::Evaluated {
                    self.resolve_promise(promise, Value::UNDEFINED);
                }
            }
            Err(error) => {
                for mut module in stack {
                    module.status = ModuleStatus::Evaluated;
                    module.error = Some(error);
                }
                self.reject_promise(promise, error);
            }
        }
        Ok(promise)
    }

    fn evaluate_synthetic(&mut self, mut module: Module) -> Result<()> {
        module.status = ModuleStatus::Evaluated;
        let Body::Synthetic { evaluate, .. } = &module.body else {
            unreachable!()
        };
        let (evaluate, realm) = (evaluate.clone(), module.realm);
        match evaluate {
            Some(evaluate) => self.in_realm(realm, |rt| evaluate(rt, module)),
            None => Ok(()),
        }
    }

    /// `InnerModuleEvaluation`
    fn evaluate_from(
        &mut self,
        mut module: Module,
        stack: &mut Vec<Module>,
        mut index: u32,
    ) -> Result<u32> {
        self.check_stack()?;
        if module.is_synthetic() {
            let promise = self.evaluate(module)?;
            self.settled_or_throw(promise)?;
            return Ok(index);
        }
        if evaluated(module) {
            return match module.error {
                None => Ok(index),
                Some(error) => self.throw(error),
            };
        }
        if module.status == ModuleStatus::Evaluating {
            return Ok(index);
        }
        module.status = ModuleStatus::Evaluating;
        module.dfs_index = index;
        module.dfs_ancestor = index;
        module.pending_dependencies = 0;
        index += 1;
        stack.push(module);

        let mut list: Vec<Module> = Vec::with_capacity(module.request_count());
        for i in 0..module.request_count() {
            let required = module.imported(i);
            match module.phase(i) {
                ImportPhase::Source => {}
                ImportPhase::Evaluation => {
                    if !list.contains(&required) {
                        list.push(required);
                    }
                }
                ImportPhase::Defer => {
                    for dependency in async_dependencies(required) {
                        if !list.contains(&dependency) {
                            list.push(dependency);
                        }
                    }
                }
            }
        }
        for mut required in list {
            index = self.evaluate_from(required, stack, index)?;
            if required.is_synthetic() {
                continue;
            }
            if required.status == ModuleStatus::Evaluating {
                module.dfs_ancestor = module.dfs_ancestor.min(required.dfs_ancestor);
            } else {
                required = required.cycle_root.unwrap_or(required);
                if let Some(error) = required.error {
                    return self.throw(error);
                }
            }
            if let AsyncOrder::At(_) = required.async_order {
                module.pending_dependencies += 1;
                required.async_parents.push(module);
            }
        }

        if module.pending_dependencies > 0 || module.has_top_level_await() {
            let mut realm = module.realm;
            module.async_order = AsyncOrder::At(realm.modules.async_count);
            realm.modules.async_count += 1;
            if module.pending_dependencies == 0 {
                self.execute_async_module(module)?;
            }
        } else {
            self.execute_module(module)?;
        }

        if module.dfs_ancestor == module.dfs_index {
            while let Some(mut done) = stack.pop() {
                done.status = if done.async_order == AsyncOrder::Unset {
                    ModuleStatus::Evaluated
                } else {
                    ModuleStatus::EvaluatingAsync
                };
                done.cycle_root = Some(module);
                if done == module {
                    break;
                }
            }
        }
        Ok(index)
    }

    /// Runs the body. With top-level await the result is a promise.
    fn execute_module(&mut self, module: Module) -> Result {
        let Body::Source(code) = &module.body else {
            unreachable!()
        };
        let (code, realm) = (*code, module.realm);
        self.in_realm(realm, |rt| {
            rt.run_code(code, module.scope, Value::UNDEFINED)
        })
    }

    /// `ExecuteAsyncModule`
    fn execute_async_module(&mut self, module: Module) -> Result<()> {
        let promise = self.execute_module(module)?;
        let promise = promise.as_object().expect("async code returns a promise");
        self.promise_callback(promise, async_module_ran, module.to_value());
        Ok(())
    }

    /// `AsyncModuleExecutionFulfilled`
    fn async_module_fulfilled(&mut self, mut module: Module) -> Result<()> {
        if module.status == ModuleStatus::Evaluated {
            debug_assert!(module.error.is_some());
            return Ok(());
        }
        self.async_module_done(module);
        let mut ready = Vec::new();
        available_ancestors(module, &mut ready);
        ready.sort_by_key(|m| match m.async_order {
            AsyncOrder::At(n) => n,
            _ => unreachable!("ancestors wait, so they are async"),
        });
        let ready: Vec<Value> = ready.into_iter().map(Module::to_value).collect();
        let ready = List::from_slice(self, &ready);
        // From here on only the list keeps them alive.
        module.async_parents.clear();
        for &m in ready.iter() {
            let m = Module::from_value(m).expect("just put there");
            if m.status == ModuleStatus::Evaluated {
                debug_assert!(m.error.is_some());
            } else if m.has_top_level_await() {
                self.execute_async_module(m)?;
            } else {
                let result = self.execute_module(m);
                match self.catch(result)? {
                    Ok(_) => self.async_module_done(m),
                    Err(error) => self.async_module_rejected(m, error),
                }
            }
        }
        Ok(())
    }

    fn async_module_done(&mut self, mut module: Module) {
        module.async_order = AsyncOrder::Done;
        module.status = ModuleStatus::Evaluated;
        if let Some(promise) = module.promise.as_object() {
            self.resolve_promise(promise, Value::UNDEFINED);
        }
    }

    /// `AsyncModuleExecutionRejected`
    fn async_module_rejected(&mut self, module: Module, error: Value) {
        // A work list: parent chains may be long. It is in the order the
        // recursion of the specification has.
        let mut todo = vec![module];
        while let Some(mut module) = todo.pop() {
            if module.status == ModuleStatus::Evaluated {
                debug_assert!(module.error.is_some());
                continue;
            }
            module.error = Some(error);
            module.status = ModuleStatus::Evaluated;
            module.async_order = AsyncOrder::Done;
            if let Some(promise) = module.promise.as_object() {
                self.reject_promise(promise, error);
            }
            todo.extend(module.async_parents.iter().rev());
        }
    }

    /// The state of a promise that must be settled: throws a rejection.
    fn settled_or_throw(&mut self, promise: Object) -> Result<()> {
        let data = promise.data::<PromiseData>().expect("a promise");
        let (state, value) = (data.state, data.value);
        match state {
            PromiseState::Fulfilled => Ok(()),
            PromiseState::Rejected => {
                self.promise_handled(promise);
                self.throw(value)
            }
            PromiseState::Pending => {
                self.throw_type("The module cannot be evaluated synchronously")
            }
        }
    }

    /// `EnsureDeferredNamespaceEvaluation`, past the check of `[[Deferred]]`
    pub(super) fn evaluate_deferred(&mut self, module: Module) -> Result<()> {
        if cycle_evaluated(module) && module.error.is_none() {
            return Ok(());
        }
        if !ready_for_sync(module, &mut Vec::new()) {
            return self.throw_type(&format!(
                "The deferred module '{}' cannot be evaluated now: it is running or needs to wait",
                module.key
            ));
        }
        let promise = self.evaluate(module)?;
        self.settled_or_throw(promise)
    }
}

/// `GatherAvailableAncestors`
fn available_ancestors(module: Module, out: &mut Vec<Module>) {
    let mut todo: Vec<Module> = module.async_parents.iter().rev().copied().collect();
    while let Some(mut m) = todo.pop() {
        let failed = m.cycle_root.is_some_and(|root| root.error.is_some());
        if out.contains(&m) || failed {
            continue;
        }
        m.pending_dependencies -= 1;
        if m.pending_dependencies == 0 {
            out.push(m);
            if !m.has_top_level_await() {
                todo.extend(m.async_parents.iter().rev());
            }
        }
    }
}

fn async_module_ran(rt: &mut Runtime, data: Value, value: Value, rejected: bool) -> Result<()> {
    let module = Module::from_value(data).expect("made by `execute_async_module`");
    if rejected {
        rt.async_module_rejected(module, value);
        return Ok(());
    }
    rt.async_module_fulfilled(module)
}
