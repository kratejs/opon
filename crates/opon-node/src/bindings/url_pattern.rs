//! `url_pattern`: the class `URLPattern`. The language of patterns is in
//! `crate::url_pattern`; this is what JavaScript sees.

use crate::support::{Binding, set, throw_code};
use crate::url_pattern::{COMPONENTS, Compiled, Component, Engine, Init, Input, Matcher, Pattern};
use opon_std::url::Url;
use opon_vm::builtins::regexp::{self, RegExpData};
use opon_vm::cell::Kind;
use opon_vm::error::ErrorKind;
use opon_vm::heap::Marker;
use opon_vm::object::NativeData;
use opon_vm::shape::attr;
use opon_vm::{Args, List, Object, Result, Runtime, Throw, Value};

/// The order in which dictionaries are read and results are written.
const SORTED: [Component; 8] = [
    Component::Hash,
    Component::Hostname,
    Component::Password,
    Component::Pathname,
    Component::Port,
    Component::Protocol,
    Component::Search,
    Component::Username,
];

pub static BINDING: Binding = Binding {
    name: "url_pattern",
    init: |rt, target| {
        let object_proto = rt.intrinsic(opon_vm::realm::Intrinsic::ObjectPrototype);
        let proto = rt.new_object_with_proto(Some(object_proto));
        let anonymous = rt.names.empty;
        for (i, component) in COMPONENTS.iter().enumerate() {
            let get = rt.new_native_function(anonymous, 0, get_component, i as i32);
            define_getter(rt, proto, component.name(), get);
        }
        let get = rt.new_native_function(
            anonymous,
            0,
            |rt, args| Ok(this(rt, args)?.pattern.has_regexp_groups().into()),
            0,
        );
        define_getter(rt, proto, "hasRegExpGroups", get);
        crate::support::methods(rt, proto, &[("exec", exec), ("test", test)]);
        rt.define_tag(proto, "URLPattern");
        let ctor = rt.new_constructor("URLPattern", 0, construct, proto);
        set(rt, target, "URLPattern", ctor.into());
        Ok(())
    },
};

/// As V8's templates have them: enumerable, and nobody can change them.
fn define_getter(rt: &mut Runtime, proto: Object, name: &str, get: Object) {
    let accessor = rt.new_accessor(get.into(), Value::UNDEFINED).to_slot();
    let key = rt.key(name);
    rt.put_own(proto, key, accessor, attr::ACCESSOR | attr::ENUMERABLE);
}

struct UrlPattern {
    pattern: Pattern,
    /// RegExp objects by component, for those that need one.
    regexps: [Value; 8],
}
impl NativeData for UrlPattern {
    const KIND: Kind = Kind::Native;
    fn trace(&self, marker: &mut Marker) {
        marker.values(&self.regexps);
    }
}

fn this(rt: &mut Runtime, args: &Args) -> Result<opon_vm::object::Data<UrlPattern>> {
    match args.this.as_object().and_then(|o| o.data::<UrlPattern>()) {
        Some(data) => Ok(data),
        None => rt.throw_type("Illegal invocation"),
    }
}

fn get_component(rt: &mut Runtime, args: &Args) -> Result {
    let data = this(rt, args)?;
    let text = data.pattern.components[args.magic() as usize].text.clone();
    Ok(rt.string_value(&text))
}

fn throw_argument<T>(rt: &mut Runtime, message: &str) -> Result<T> {
    throw_code(rt, ErrorKind::Type, "ERR_INVALID_ARG_TYPE", message)
}
fn throw_invalid<T>(rt: &mut Runtime) -> Result<T> {
    throw_code(
        rt,
        ErrorKind::Type,
        "ERR_INVALID_URL_PATTERN",
        "Failed to construct URLPattern",
    )
}

/// `new URLPattern(input, options)` or `(input, baseURL, options)`
fn construct(rt: &mut Runtime, args: &Args) -> Result {
    if !args.is_construct() {
        return throw_code(
            rt,
            ErrorKind::Type,
            "ERR_CONSTRUCT_CALL_REQUIRED",
            "Cannot call constructor without `new`",
        );
    }
    let Some(input) = read_input(rt, args.get(0))? else {
        return throw_argument(rt, "Input must be an object or a string");
    };
    let mut base = None;
    let mut options = args.get(1);
    if args.len() > 2 {
        let text = args.get(1);
        if text.as_string().is_none() && !text.is_nullish() && text.as_object().is_none() {
            return throw_argument(rt, "baseURL must be a string");
        }
        base = Some(rt.to_string(text)?.to_rust_string());
        options = args.get(2);
        if !options.is_nullish() && options.as_object().is_none() {
            return throw_argument(rt, "options must be an object");
        }
    } else if let Some(text) = options.as_string() {
        base = Some(text.to_rust_string());
        options = Value::UNDEFINED;
    } else if !options.is_nullish() && options.as_object().is_none() {
        return throw_argument(rt, "second argument must be a string or object");
    }
    let mut ignore_case = false;
    if let Some(options) = options.as_object() {
        let value = rt.get_str(options, "ignoreCase")?;
        ignore_case = opon_vm::convert::to_boolean(value);
    }
    let regexps = List::new(rt);
    let mut engine = RegExps {
        rt,
        regexps,
        failed: None,
    };
    let pattern = Pattern::new(input, base.as_deref(), ignore_case, &mut engine);
    let RegExps {
        regexps, failed, ..
    } = engine;
    if let Some(throw) = failed {
        if rt.is_uncatchable() {
            return Err(throw);
        }
        // The pattern of a group is not one.
        rt.take_exception();
    }
    let Some(pattern) = pattern else {
        return throw_invalid(rt);
    };
    let proto = crate::support::new_target_prototype(rt, args)?;
    let mut list = [Value::UNDEFINED; 8];
    for (slot, &regexp) in list.iter_mut().zip(regexps.iter()) {
        *slot = regexp;
    }
    Ok(rt
        .new_native(
            Some(proto),
            UrlPattern {
                pattern,
                regexps: list,
            },
        )
        .into())
}

/// Makes the regular expressions of a pattern.
struct RegExps<'a> {
    rt: &'a mut Runtime,
    /// Those kept so far: undefined for a component that does without.
    regexps: List,
    failed: Option<Throw>,
}
impl RegExps<'_> {
    fn make(&mut self, compiled: &Compiled) -> Option<Value> {
        let Matcher::Regexp(source) = &compiled.matcher else {
            return Some(Value::UNDEFINED);
        };
        let source = self.rt.string_value(source);
        let flags = self
            .rt
            .string_value(if compiled.ignore_case { "vi" } else { "v" });
        match regexp::create(self.rt, source, flags) {
            Ok(regexp) => Some(regexp.into()),
            Err(throw) => {
                self.failed = Some(throw);
                None
            }
        }
    }
}
impl Engine for RegExps<'_> {
    fn keep(&mut self, compiled: &Compiled) -> bool {
        let Some(regexp) = self.make(compiled) else {
            return false;
        };
        self.regexps.push(self.rt, regexp);
        true
    }
    fn matches_any(&mut self, compiled: &Compiled, texts: &[&str]) -> Option<bool> {
        let regexp = self.make(compiled)?;
        for text in texts {
            match match_component(self.rt, compiled, regexp, text, None) {
                Ok(false) => {}
                Ok(true) => return Some(true),
                Err(throw) => {
                    self.failed = Some(throw);
                    return None;
                }
            }
        }
        Some(false)
    }
}

/// A string, or a dictionary. Nothing if it is neither.
fn read_input(rt: &mut Runtime, value: Value) -> Result<Option<Input>> {
    if value.is_nullish() {
        return Ok(Some(Input::Init(Init::default())));
    }
    if let Some(text) = value.as_string() {
        return Ok(Some(Input::Text(text.to_rust_string())));
    }
    let Some(object) = value.as_object() else {
        return Ok(None);
    };
    let mut init = Init::default();
    let base = rt.get_str(object, "baseURL")?;
    if !base.is_undefined() {
        init.base_url = Some(rt.to_string(base)?.to_rust_string());
    }
    for component in SORTED {
        let value = rt.get_str(object, component.name())?;
        if !value.is_undefined() {
            init.parts[component as usize] = Some(rt.to_string(value)?.to_rust_string());
        }
    }
    Ok(Some(Input::Init(init)))
}

/// The arguments of `exec` and `test`, and what the parts of the URL are.
/// Nothing if there is no such URL.
struct Subject {
    input: Input,
    base: Option<String>,
    parts: Option<[String; 8]>,
}
fn read_subject(rt: &mut Runtime, args: &Args, method: &str) -> Result<Subject> {
    let Some(input) = read_input(rt, args.get(0))? else {
        return throw_argument(rt, "URLPattern input needs to be a string or an object");
    };
    let base = match args.get(1) {
        base if base.is_undefined() => None,
        base if base.is_null() => Some("null".to_string()),
        base => match base.as_string() {
            Some(text) => Some(text.to_rust_string()),
            None => return throw_argument(rt, "baseURL must be a string"),
        },
    };
    let parts = match (&input, &base) {
        (Input::Init(_), Some(_)) => {
            let message = format!("Failed to {method} URLPattern");
            return throw_code(rt, ErrorKind::Type, "ERR_OPERATION_FAILED", &message);
        }
        (Input::Init(init), None) => init.as_url_parts(),
        (Input::Text(text), None) => {
            Url::parse(text, None).map(|u| crate::url_pattern::url_parts(&u))
        }
        (Input::Text(text), Some(base)) => Url::parse(base, None)
            .and_then(|base| Url::parse(text, Some(&base)))
            .map(|u| crate::url_pattern::url_parts(&u)),
    };
    Ok(Subject { input, base, parts })
}

/// Matches one component. Its groups go into `groups`, unless that is none.
fn match_component(
    rt: &mut Runtime,
    compiled: &Compiled,
    regexp: Value,
    input: &str,
    groups: Option<Object>,
) -> Result<bool> {
    match &compiled.matcher {
        Matcher::Exact(text) if compiled.ignore_case => Ok(input.eq_ignore_ascii_case(text)),
        Matcher::Exact(text) => Ok(input == text),
        Matcher::Anything => {
            if let Some(groups) = groups {
                let value = rt.string_value(input);
                set(rt, groups, &compiled.group_names[0], value);
            }
            Ok(true)
        }
        Matcher::Regexp(_) => {
            let subject = rt.new_string(input);
            let regexp = regexp.as_object().expect("made with the pattern");
            let program = regexp.data::<RegExpData>().expect("a RegExp").compiled;
            // Not `exec`, which programs can replace and `RegExp.$1` shows.
            if !regexp::run(rt, program, subject, 0, false)? {
                return Ok(false);
            }
            if let Some(groups) = groups {
                for (i, name) in compiled.group_names.iter().enumerate() {
                    let value = if i < program.capture_count() {
                        regexp::capture(rt, subject, i + 1)
                    } else {
                        Value::UNDEFINED
                    };
                    set(rt, groups, name, value);
                }
            }
            Ok(true)
        }
    }
}

fn test(rt: &mut Runtime, args: &Args) -> Result {
    let data = this(rt, args)?;
    let subject = read_subject(rt, args, "test")?;
    let Some(parts) = subject.parts else {
        return Ok(Value::FALSE);
    };
    for component in COMPONENTS {
        let i = component as usize;
        let compiled = &data.pattern.components[i];
        if !match_component(rt, compiled, data.regexps[i], &parts[i], None)? {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

fn exec(rt: &mut Runtime, args: &Args) -> Result {
    let data = this(rt, args)?;
    let subject = read_subject(rt, args, "exec")?;
    let Some(parts) = subject.parts else {
        return Ok(Value::NULL);
    };
    let mut results = List::new(rt);
    for component in SORTED {
        let i = component as usize;
        let groups = rt.new_object();
        let compiled = &data.pattern.components[i];
        if !match_component(rt, compiled, data.regexps[i], &parts[i], Some(groups))? {
            return Ok(Value::NULL);
        }
        let result = rt.new_object();
        set(rt, result, "groups", groups.into());
        let input = rt.string_value(&parts[i]);
        set(rt, result, "input", input);
        results.push(rt, result.into());
    }
    let inputs = rt.new_array();
    let input = match &subject.input {
        Input::Text(text) => rt.string_value(text),
        Input::Init(init) => write_init(rt, init).into(),
    };
    crate::support::push(rt, inputs, input);
    if let Some(base) = &subject.base {
        let base = rt.string_value(base);
        crate::support::push(rt, inputs, base);
    }
    let result = rt.new_object_with_proto(None);
    for (i, component) in SORTED.iter().enumerate() {
        // `inputs` has its place in the order of the names.
        if *component == Component::Password {
            set(rt, result, "inputs", inputs.into());
        }
        let value = results[i];
        set(rt, result, component.name(), value);
    }
    Ok(result.into())
}

/// The dictionary again, with what was in it.
fn write_init(rt: &mut Runtime, init: &Init) -> Object {
    let object = rt.new_object();
    if let Some(base) = &init.base_url {
        crate::support::set_string(rt, object, "baseURL", base);
    }
    for component in SORTED {
        if let Some(value) = &init.parts[component as usize] {
            crate::support::set_string(rt, object, component.name(), value);
        }
    }
    object
}
