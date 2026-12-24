use alloc::string::String;
use core::{error::Error as ErrorTrait, fmt};

use crate::{Ctx, Error, Object, Result, atom::PredefinedAtom, convert::Coerced};
use opon_vm::error::ErrorKind;

/// A JavaScript instance of Error
///
/// Will turn into a error when converted to JavaScript but won't automatically be thrown.
#[repr(transparent)]
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct Exception<'js>(pub(crate) Object<'js>);

impl<'js> ErrorTrait for Exception<'js> {}

impl fmt::Debug for Exception<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exception")
            .field("message", &self.message())
            .field("stack", &self.stack())
            .finish()
    }
}

impl<'js> Exception<'js> {
    /// Turns the exception into the underlying object.
    pub fn into_object(self) -> Object<'js> {
        self.0
    }

    /// Returns a reference to the underlying object.
    pub fn as_object(&self) -> &Object<'js> {
        &self.0
    }

    /// Creates an exception from an object if it is an instance of error.
    pub fn from_object(obj: Object<'js>) -> Option<Self> {
        if obj.is_error() {
            Some(Self(obj))
        } else {
            None
        }
    }

    /// Creates a new exception with a given message.
    pub fn from_message(ctx: Ctx<'js>, message: &str) -> Result<Self> {
        let error = ctx.in_realm(|rt| rt.new_error(ErrorKind::Error, message));
        Ok(Exception(Object::from_js_value(ctx, error)))
    }

    /// Returns the message of the error.
    ///
    /// Same as retrieving `error.message` in JavaScript.
    pub fn message(&self) -> Option<String> {
        self.get::<_, Option<Coerced<String>>>(PredefinedAtom::Message)
            .ok()
            .and_then(|x| x)
            .map(|x| x.0)
    }

    /// Returns the error stack.
    ///
    /// Same as retrieving `error.stack` in JavaScript.
    pub fn stack(&self) -> Option<String> {
        self.get::<_, Option<Coerced<String>>>(PredefinedAtom::Stack)
            .ok()
            .and_then(|x| x)
            .map(|x| x.0)
    }

    /// Throws a new generic error.
    ///
    /// Equivalent to:
    /// ```rust
    /// # use opon::{Runtime,Context,Exception};
    /// # let rt = Runtime::new().unwrap();
    /// # let ctx = Context::full(&rt).unwrap();
    /// # ctx.with(|ctx|{
    /// # let _ = {
    /// # let message = "";
    /// let (Ok(e) | Err(e)) = Exception::from_message(ctx, message).map(|x| x.throw());
    /// e
    /// # };
    /// # })
    /// ```
    pub fn throw_message(ctx: &Ctx<'js>, message: &str) -> Error {
        let (Ok(e) | Err(e)) = Self::from_message(ctx.clone(), message).map(|x| x.throw());
        e
    }

    /// Throws a new syntax error.
    pub fn throw_syntax(ctx: &Ctx<'js>, message: &str) -> Error {
        throw_kind(ctx, ErrorKind::Syntax, message)
    }

    /// Throws a new type error.
    pub fn throw_type(ctx: &Ctx<'js>, message: &str) -> Error {
        throw_kind(ctx, ErrorKind::Type, message)
    }

    /// Throws a new reference error.
    pub fn throw_reference(ctx: &Ctx<'js>, message: &str) -> Error {
        throw_kind(ctx, ErrorKind::Reference, message)
    }

    /// Throws a new range error.
    pub fn throw_range(ctx: &Ctx<'js>, message: &str) -> Error {
        throw_kind(ctx, ErrorKind::Range, message)
    }

    /// Throws a new internal error.
    pub fn throw_internal(ctx: &Ctx<'js>, message: &str) -> Error {
        throw_kind(ctx, ErrorKind::Internal, message)
    }

    /// Throws a new DOMException.
    pub fn throw_dom(ctx: &Ctx<'js>, name: &str, message: &str) -> Error {
        match dom_exception(ctx, name, message) {
            Ok(exception) => ctx.throw(exception),
            Err(error) => error,
        }
    }

    /// Sets the exception as the current error and returns `Error::Exception`
    pub fn throw(self) -> Error {
        let ctx = self.ctx().clone();
        ctx.throw(self.0.into_value())
    }
}

impl fmt::Display for Exception<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        "Error:".fmt(f)?;
        if let Some(message) = self.message() {
            ' '.fmt(f)?;
            message.fmt(f)?;
        }
        if let Some(stack) = self.stack() {
            '\n'.fmt(f)?;
            stack.fmt(f)?;
        }
        Ok(())
    }
}

#[cold]
fn throw_kind(ctx: &Ctx, kind: ErrorKind, message: &str) -> Error {
    let _ = ctx.in_realm(|rt| rt.throw_error::<()>(kind, message));
    Error::Exception
}

/// `new DOMException(message, name)`, or an error of that name if the context
/// has no such class.
fn dom_exception<'js>(ctx: &Ctx<'js>, name: &str, message: &str) -> Result<crate::Value<'js>> {
    let class = ctx.globals().get::<_, crate::Value>("DOMException")?;
    if let Some(class) = class.as_constructor() {
        return class.construct((message, name));
    }
    let error = Exception::from_message(ctx.clone(), message)?;
    error.prop(
        PredefinedAtom::Name,
        crate::object::Property::from(name)
            .writable()
            .configurable(),
    )?;
    Ok(error.into_value())
}

#[cfg(test)]
mod test {
    use crate::{
        Context, Error, Exception, Object, Runtime, atom::PredefinedAtom, context::intrinsic,
    };

    #[test]
    fn test_throw_dom() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::custom::<intrinsic::DOMException>(&rt).unwrap();
        ctx.with(|ctx| {
            let e = Exception::throw_dom(&ctx, "SyntaxError", "oh no");
            assert!(matches!(e, Error::Exception), "{e}");
            let exception = ctx.catch().into_object().unwrap();
            assert!(
                exception.is_instance_of(
                    ctx.globals()
                        .get::<_, Object>(PredefinedAtom::DOMException)
                        .unwrap()
                )
            );
            assert_eq!(
                exception.get::<_, i32>("code").unwrap(),
                // SyntaxError's legacy code
                12
            );
        });
    }
}
