//! `ResolveExport`, `Link` and module scopes.

use super::{Binding, Body, Module, ModuleStatus, Target, target_of};
use crate::code::ScopeInfo;
use crate::object::Internal;
use crate::runtime::{Result, Runtime};
use crate::scope::Scope;
use crate::symbol::PropertyKey;
use crate::value::Value;
use opon_bytecode::unit::BindingKind;
use opon_syntax::ast::{ImportName, ImportPhase};
use std::collections::HashSet;

/// What `ResolveExport` finds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resolution {
    NotFound,
    Ambiguous,
    Found(Module, Target),
}

/// `resolveSet`: modules and names already looked at.
type Seen = HashSet<(u64, PropertyKey)>;

impl Runtime {
    /// `module.ResolveExport(name)`
    pub(super) fn resolve_export(
        &mut self,
        module: Module,
        name: PropertyKey,
    ) -> Result<Resolution> {
        self.resolve_export_in(module, name, &mut Seen::new())
    }

    fn resolve_export_in(
        &mut self,
        module: Module,
        name: PropertyKey,
        seen: &mut Seen,
    ) -> Result<Resolution> {
        self.check_stack()?;
        self.know_exports(module);
        if let Some(&slot) = module.local_exports.get(&name) {
            return Ok(Resolution::Found(module, Target::Slot(slot)));
        }
        let Body::Source(code) = &module.body else {
            return Ok(Resolution::NotFound);
        };
        let unit = code.unit.clone();
        if !seen.insert((module.to_value().0, name)) {
            // A circular request.
            return Ok(Resolution::NotFound);
        }
        let record = unit.unit.module.as_ref().expect("a module's unit");
        if let Some(&index) = module.indirect_exports.get(&name) {
            let (request, import, _) = record.indirect_exports[index as usize];
            let imported = module.imported(request as usize);
            return match import {
                ImportName::Named(name) => {
                    let name = unit.key(self, name);
                    self.resolve_export_in(imported, name, seen)
                }
                _ => {
                    let target = target_of(import, module.phase(request as usize));
                    Ok(Resolution::Found(
                        imported,
                        target.expect("not a named import"),
                    ))
                }
            };
        }
        // `export *` never provides a default export.
        if name == self.names.default {
            return Ok(Resolution::NotFound);
        }
        let mut found = Resolution::NotFound;
        for &request in &record.star_exports {
            let imported = module.imported(request as usize);
            match self.resolve_export_in(imported, name, seen)? {
                Resolution::NotFound => {}
                Resolution::Ambiguous => return Ok(Resolution::Ambiguous),
                other if found == Resolution::NotFound => found = other,
                other if found != other => return Ok(Resolution::Ambiguous),
                _ => {}
            }
        }
        Ok(found)
    }

    /// `module.Link()`
    pub fn link_module(&mut self, module: Module) -> Result<()> {
        self.enter(|rt| {
            // Everything on the stack is reachable from `module`.
            let mut stack = Vec::new();
            let result = rt.link_from(module, &mut stack, 0);
            if result.is_err() {
                for mut module in stack {
                    module.status = ModuleStatus::Unlinked;
                }
            }
            result.map(drop)
        })
    }

    /// `InnerModuleLinking`
    fn link_from(
        &mut self,
        mut module: Module,
        stack: &mut Vec<Module>,
        mut index: u32,
    ) -> Result<u32> {
        self.check_stack()?;
        match module.status {
            ModuleStatus::Unlinked => {}
            ModuleStatus::New => {
                return self
                    .throw_type(&format!("The module '{}' has not been loaded", module.key));
            }
            _ => return Ok(index),
        }
        module.status = ModuleStatus::Linking;
        module.dfs_index = index;
        module.dfs_ancestor = index;
        index += 1;
        stack.push(module);
        for i in 0..module.request_count() {
            if module.phase(i) == ImportPhase::Source {
                continue;
            }
            let required = module.imported(i);
            index = self.link_from(required, stack, index)?;
            if required.status == ModuleStatus::Linking {
                module.dfs_ancestor = module.dfs_ancestor.min(required.dfs_ancestor);
            }
        }
        self.initialize_environment(module)?;
        if module.dfs_ancestor == module.dfs_index {
            while let Some(mut done) = stack.pop() {
                done.status = ModuleStatus::Linked;
                if done == module {
                    break;
                }
            }
        }
        Ok(index)
    }

    #[cold]
    fn throw_unresolved<T>(
        &mut self,
        module: Module,
        position: Option<u32>,
        request: u32,
        name: PropertyKey,
        found: Resolution,
    ) -> Result<T> {
        let Body::Source(code) = &module.body else {
            unreachable!()
        };
        let unit = code.unit.clone();
        let record = unit.unit.module.as_ref().expect("a module's unit");
        let specifier = unit
            .unit
            .names
            .get(record.requests[request as usize].specifier);
        let specifier = String::from_utf8_lossy(&specifier);
        let name = name.display();
        let message = if found == Resolution::Ambiguous {
            format!(
                "The requested module '{specifier}' contains conflicting star exports for name '{name}'"
            )
        } else {
            format!("The requested module '{specifier}' does not provide an export named '{name}'")
        };
        let start = position.unwrap_or(0);
        // The name is what the arrow points at.
        let text = unit.source.text.get(start as usize..).unwrap_or(&[]);
        let is_word =
            |b: &&u8| b.is_ascii_alphanumeric() || **b >= 0x80 || matches!(b, b'_' | b'$');
        let end = start + text.iter().take_while(is_word).count() as u32;
        let error = opon_syntax::SyntaxError {
            message,
            span: opon_syntax::ast::Span::new(start, end),
            kind: opon_syntax::ErrorKind::Syntax,
        };
        self.throw_syntax_error(&error, &unit.source)
    }

    /// The module's scope. In a cycle, importers may bind to it before the
    /// module itself is linked, so it is made once and then only filled in.
    fn module_scope(&mut self, mut module: Module) -> Scope {
        if module.scope.is_cell() {
            // SAFETY: only this function and `new_synthetic` write it.
            return unsafe { Scope::from_value(module.scope) };
        }
        let record = module.record().expect("others are made with a scope");
        let scope = self.new_scope(None, record.scope.names.len(), Value::EMPTY);
        module.scope = scope.to_value();
        scope.set_info(module.to_value());
        scope
    }

    /// See `names_in_scope`.
    #[cold]
    pub(super) fn module_scope_info(&mut self, module: Module) -> Internal<ScopeInfo> {
        let Body::Source(code) = &module.body else {
            unreachable!("only source modules have such scopes")
        };
        let unit = code.unit.clone();
        let record = unit.unit.module.as_ref().expect("a module's unit");
        // The unit keeps the names alive.
        let names = record.scope.names.iter();
        let names = names.map(|&(name, kind)| (unit.key(self, name), kind));
        let names = names.collect();
        self.new_internal(ScopeInfo {
            names,
            is_var_scope: false,
            params_only: false,
            added: None,
        })
    }

    /// `InitializeEnvironment`
    fn initialize_environment(&mut self, module: Module) -> Result<()> {
        let Body::Source(code) = &module.body else {
            unreachable!("only source modules link")
        };
        let code = *code;
        let unit = code.unit.clone();
        let record = unit.unit.module.as_ref().expect("a module's unit");
        for &(request, import, exported) in &record.indirect_exports {
            let exported = unit.key(self, exported);
            match self.resolve_export(module, exported)? {
                Resolution::Found(..) => {}
                other => {
                    let name = match import {
                        ImportName::Named(name) => unit.key(self, name),
                        _ => exported,
                    };
                    return self.throw_unresolved(module, None, request, name, other);
                }
            }
        }

        let scope = self.module_scope(module);
        for (slot, &(_, kind)) in record.scope.names.iter().enumerate() {
            let is_early = !kind.is_lexical() && kind != BindingKind::Import;
            scope.set(
                slot,
                if is_early {
                    Value::UNDEFINED
                } else {
                    Value::EMPTY
                },
            );
        }

        for import in &record.imports {
            let imported = module.imported(import.request as usize);
            let (imported, target) = match import.import {
                ImportName::Named(name) => {
                    let name = unit.key(self, name);
                    match self.resolve_export(imported, name)? {
                        Resolution::Found(module, target) => (module, target),
                        other => {
                            let at = Some(import.position);
                            return self.throw_unresolved(module, at, import.request, name, other);
                        }
                    }
                }
                other => {
                    let target = target_of(other, module.phase(import.request as usize));
                    (imported, target.expect("not a named import"))
                }
            };
            // An import nobody reads has no slot, but its errors count.
            let value = match target {
                Target::Slot(_) if import.slot == u32::MAX => continue,
                Target::Slot(slot) => {
                    let binding = Binding {
                        scope: self.module_scope(imported),
                        slot: slot as usize,
                    };
                    self.new_internal(binding).to_value()
                }
                Target::Namespace => self.module_namespace(imported)?.into(),
                Target::DeferredNamespace => self.deferred_module_namespace(imported)?.into(),
                Target::Source => self.module_source_object(imported)?,
            };
            if import.slot != u32::MAX {
                scope.set(import.slot as usize, value);
            }
        }

        self.ready_code(code)?;
        for &(slot, local) in &record.functions {
            let inner = self.code_of(&unit, code.functions[local as usize]);
            let f = self.new_closure(inner, scope.to_value());
            scope.set(slot as usize, f.into());
        }
        Ok(())
    }
}
