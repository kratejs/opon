use crate::{Ctx, Result, StdString, Value, util::Sealed};
use core::{marker::PhantomData, str};
use opon_vm::{self as vm, eval::to_wtf8, string::Text};

/// Rust representation of a JavaScript string.
#[derive(Debug, Clone, PartialEq, Hash)]
#[repr(transparent)]
pub struct String<'js>(pub(crate) Value<'js>);

impl<'js> String<'js> {
    /// Convert the JavaScript string to a Rust string.
    pub fn to_string(&self) -> Result<StdString> {
        match self.text() {
            Text::Latin1(text) => Ok(latin1_to_string(text)),
            Text::Utf16(text) => match StdString::from_utf16(text) {
                Ok(text) => Ok(text),
                // For the error, which says where the surrogate is.
                Err(_) => Ok(StdString::from_utf8(to_wtf8(self.raw()))?),
            },
        }
    }

    /// Convert the JavaScript string to a Rust string, replacing invalid UTF-8
    /// sequences with the Unicode replacement character (`U+FFFD`).
    pub fn to_string_lossy(&self) -> Result<StdString> {
        Ok(match self.text() {
            Text::Latin1(text) => latin1_to_string(text),
            Text::Utf16(text) => StdString::from_utf16_lossy(text),
        })
    }

    /// Convert the Javascript string to a Javascript C string.
    pub fn to_cstring(self) -> Result<CString<'js>> {
        CString::from_string(self)
    }

    /// Create a new JavaScript string from an Rust string.
    pub fn from_str(ctx: Ctx<'js>, s: &str) -> Result<Self> {
        let string = ctx.make(|rt| rt.new_string(s))?;
        Ok(String::from_js_value(ctx, string))
    }

    fn raw(&self) -> vm::JsString {
        self.as_js_value().as_string().expect("a string")
    }
    /// Valid while this string is.
    fn text(&self) -> Text<'_> {
        self.raw().text()
    }

    /// Makes a string from UTF-16 code units, which need not be valid.
    pub fn from_utf16(ctx: Ctx<'js>, units: &[u16]) -> Result<Self> {
        let string = ctx.make(|rt| rt.new_utf16(units))?;
        Ok(String::from_js_value(ctx, string))
    }

    /// Makes a string from Latin-1 text: each byte is a character.
    pub fn from_latin1(ctx: Ctx<'js>, bytes: &[u8]) -> Result<Self> {
        let string = ctx.make(|rt| rt.new_latin1(bytes))?;
        Ok(String::from_js_value(ctx, string))
    }

    /// The number of UTF-16 code units: the `length` in JavaScript.
    pub fn len(&self) -> usize {
        self.raw().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The text without a copy, if it is held as Latin-1.
    ///
    /// # Safety
    /// While the text is borrowed, the runtime must not be used: not even
    /// reading a property is allowed. The engine may change how it holds a
    /// string at any time.
    pub unsafe fn as_latin1(&self) -> Option<&[u8]> {
        match self.text() {
            Text::Latin1(text) => Some(text),
            Text::Utf16(_) => None,
        }
    }

    /// The text without a copy, if it is held as UTF-16.
    ///
    /// # Safety
    /// See [`String::as_latin1`].
    pub unsafe fn as_utf16(&self) -> Option<&[u16]> {
        match self.text() {
            Text::Utf16(text) => Some(text),
            Text::Latin1(_) => None,
        }
    }

    /// The text without a copy, if it is ASCII.
    ///
    /// # Safety
    /// See [`String::as_latin1`].
    pub unsafe fn as_ascii(&self) -> Option<&str> {
        // SAFETY: by the contract.
        let text = unsafe { self.as_latin1() }?;
        if text.is_ascii() {
            str::from_utf8(text).ok()
        } else {
            None
        }
    }

    /// The text as Latin-1, one byte for each character, if that is possible.
    pub fn to_latin1(&self) -> Option<Vec<u8>> {
        match self.text() {
            Text::Latin1(text) => Some(text.to_vec()),
            Text::Utf16(text) => text.iter().map(|&u| u8::try_from(u).ok()).collect(),
        }
    }

    /// The UTF-16 code units.
    pub fn to_utf16(&self) -> Vec<u16> {
        self.text().to_vec()
    }
}

fn latin1_to_string(text: &[u8]) -> StdString {
    if text.is_ascii() {
        // SAFETY: ASCII is UTF-8.
        return unsafe { StdString::from_utf8_unchecked(text.to_vec()) };
    }
    text.iter().map(|&b| b as char).collect()
}

impl PartialEq<str> for String<'_> {
    fn eq(&self, other: &str) -> bool {
        self.text() == *other
    }
}

/// Encoding marker for a JavaScript C string.
pub trait CStringEncoding: Sealed + 'static {}

/// A JavaScript C string validated as WTF-8.
#[derive(Debug, Clone, Copy)]
pub struct Wtf8;
impl Sealed for Wtf8 {}
impl CStringEncoding for Wtf8 {}

/// A JavaScript C string validated as UTF-8.
#[derive(Debug, Clone, Copy)]
pub struct Utf8;
impl Sealed for Utf8 {}
impl CStringEncoding for Utf8 {}

/// Rust representation of a JavaScript C string.
///
/// JavaScript strings may hold lone surrogates, which UTF-8 cannot express but WTF-8 can. The default `CString<'js, Wtf8>` exposes
/// bytes only; call [`CString::validate`] to obtain a `CString<'js, Utf8>` with
/// access to UTF-8 string slices.
#[derive(Debug)]
pub struct CString<'js, E: CStringEncoding = Wtf8> {
    /// Ends with a NUL that does not belong to the text.
    bytes: Vec<u8>,
    _ctx: PhantomData<Value<'js>>,
    _encoding: PhantomData<E>,
}

impl<'js> CString<'js> {
    /// Create a new C string from a JavaScript string.
    pub fn from_string(string: String<'js>) -> Result<Self> {
        let mut bytes = to_wtf8(string.raw());
        bytes.push(0);
        Ok(CString {
            bytes,
            _ctx: PhantomData,
            _encoding: PhantomData,
        })
    }

    /// Checks that the text is UTF-8: that it has no lone surrogates.
    pub fn validate(self) -> Result<CString<'js, Utf8>> {
        str::from_utf8(self.as_bytes())?;
        Ok(CString {
            bytes: self.bytes,
            _ctx: PhantomData,
            _encoding: PhantomData,
        })
    }
}

impl<'js, E: CStringEncoding> CString<'js, E> {
    /// Converts the text back to a JavaScript string.
    pub fn to_value(&self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let string = ctx.rt().new_wtf8(self.as_bytes());
        Ok(Value::from_js_value(ctx.clone(), string.into()))
    }

    /// The text without the terminating NUL.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.bytes.len() - 1]
    }

    /// Returns a pointer to the text, which ends with a NUL. It may contain
    /// others.
    pub fn as_ptr(&self) -> *const core::ffi::c_char {
        self.bytes.as_ptr().cast()
    }

    /// Returns the length of the text in bytes, excluding the terminating NUL.
    pub fn len(&self) -> usize {
        self.bytes.len() - 1
    }

    /// Returns if the C string is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<'js> CString<'js, Utf8> {
    /// The text as a Rust string.
    pub fn as_str(&self) -> &str {
        // SAFETY: checked by `validate`, the only way to make one.
        unsafe { str::from_utf8_unchecked(self.as_bytes()) }
    }
}

impl<'js> AsRef<str> for CString<'js, Utf8> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl<'js> AsRef<std::path::Path> for CString<'js, Utf8> {
    fn as_ref(&self) -> &std::path::Path {
        std::path::Path::new(self.as_str())
    }
}
impl<'js> core::ops::Deref for CString<'js, Utf8> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}
impl<'js> AsRef<std::ffi::OsStr> for CString<'js, Utf8> {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.as_str().as_ref()
    }
}
impl<'js, E: CStringEncoding> AsRef<[u8]> for CString<'js, E> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}
impl<'js, E: CStringEncoding, Other: CStringEncoding> PartialEq<CString<'js, Other>>
    for CString<'js, E>
{
    fn eq(&self, other: &CString<'js, Other>) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}
impl<'js, E: CStringEncoding> Eq for CString<'js, E> {}
impl<'js, E: CStringEncoding> core::hash::Hash for CString<'js, E> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        core::hash::Hash::hash(self.as_bytes(), state)
    }
}

#[cfg(test)]
mod test {
    use crate::{prelude::*, *};
    #[test]
    fn from_javascript() {
        test_with(|ctx| {
            let s: String = ctx.eval(" 'foo bar baz' ").unwrap();
            assert_eq!(s.to_string().unwrap(), "foo bar baz");
        });
    }

    #[test]
    fn string_conversions() {
        test_with(|ctx| {
            let string: String = ctx.eval(r#""hello\u0000\u{1f600}""#).unwrap();
            let cstring = string.clone().to_cstring().unwrap();
            assert_eq!(string.to_string().unwrap(), "hello\0😀");
            assert_eq!(string.to_string_lossy().unwrap(), "hello\0😀");
            let owned = CString::from_string(string).unwrap();
            assert_eq!(cstring, owned);
            assert_eq!(cstring.as_bytes(), "hello\0😀".as_bytes());

            let invalid: String = ctx.eval(r#""\ud800""#).unwrap();
            assert!(matches!(invalid.to_string(), Err(Error::Utf8(_))));
            assert_eq!(
                invalid.clone().to_cstring().unwrap().as_bytes(),
                &[0xed, 0xa0, 0x80]
            );
            assert!(invalid.to_string_lossy().is_ok());
        });
    }

    #[test]
    fn to_string_lossy() {
        test_with(|ctx| {
            for (source, expected) in [
                (r#""""#, ""),
                (r#""hello\u0000\u{1f600}""#, "hello\0😀"),
                (r#""a\ud800b\udfffc""#, "a\u{FFFD}b\u{FFFD}c"),
                (r#""\ud83d\ude00""#, "😀"),
            ] {
                let string: String = ctx.eval(source).unwrap();
                assert_eq!(string.to_string_lossy().unwrap(), expected);
            }
        });
    }

    #[test]
    fn to_javascript() {
        test_with(|ctx| {
            let string = String::from_str(ctx.clone(), "foo").unwrap();
            let func: Function = ctx.eval("x =>  x + 'bar'").unwrap();
            let text: StdString = (string,).apply(&func).unwrap();
            assert_eq!(text, "foobar".to_string());
        });
    }

    #[test]
    fn from_javascript_c() {
        test_with(|ctx| {
            let s: CString<Utf8> = ctx.eval(" 'foo bar baz' ").unwrap();
            assert_eq!(s.as_str(), "foo bar baz");
        });
    }

    #[test]
    fn cstring_validation() {
        test_with(|ctx| {
            let string: CString = ctx.eval(r#""hello\u0000\u{1f600}""#).unwrap();
            let expected = "hello\0😀";
            assert_eq!(string.as_bytes(), expected.as_bytes());
            assert_eq!(AsRef::<[u8]>::as_ref(&string), expected.as_bytes());
            assert_eq!(string.len(), expected.len());
            assert!(!string.is_empty());
            let ptr = string.as_ptr();
            let validated = string.validate().unwrap();
            assert_eq!(validated.as_ptr(), ptr);
            assert_eq!(validated.as_str(), expected);
            assert_eq!(validated.as_bytes(), expected.as_bytes());
            assert_eq!(AsRef::<str>::as_ref(&validated), expected);
            assert_eq!(&*validated, expected);

            let empty: CString = ctx.eval("''").unwrap();
            assert!(empty.is_empty());
            assert_eq!(empty.validate().unwrap().as_str(), "");
        });
    }

    #[test]
    fn cstring_lone_surrogates() {
        test_with(|ctx| {
            for (source, bytes) in [
                (r#""\ud800""#, &[0xed, 0xa0, 0x80][..]),
                (r#""\udfff""#, &[0xed, 0xbf, 0xbf][..]),
            ] {
                let string: CString = ctx.eval(source).unwrap();
                assert_eq!(string.as_bytes(), bytes);
                assert_eq!(AsRef::<[u8]>::as_ref(&string), bytes);
                assert!(matches!(string.validate(), Err(Error::Utf8(_))));
                assert!(matches!(
                    ctx.eval::<CString<Utf8>, _>(source),
                    Err(Error::Utf8(_))
                ));
            }
        });
    }

    #[test]
    fn cstring_wtf8_round_trip() {
        test_with(|ctx| {
            for source in [r#""\ud800""#, r#""\udfff""#, r#""a\u0000\ud800\u{1f600}z""#] {
                let string: CString = ctx.eval(source).unwrap();
                let value = (&string).into_js(&ctx).unwrap();
                let borrowed: CString = CString::from_js(&ctx, value).unwrap();
                assert_eq!(borrowed.as_bytes(), string.as_bytes());

                let value = string.into_js(&ctx).unwrap();
                let owned: CString = CString::from_js(&ctx, value).unwrap();
                assert_eq!(owned.as_bytes(), borrowed.as_bytes());
            }
        });
    }

    #[test]
    fn cstring_equality_and_hash() {
        use core::hash::{Hash, Hasher};

        test_with(|ctx| {
            let raw: CString = ctx.eval("'hello'").unwrap();
            let validated: CString<Utf8> = ctx.eval("'hello'").unwrap();
            assert_eq!(raw, validated);
            let mut raw_hash = std::collections::hash_map::DefaultHasher::new();
            let mut validated_hash = std::collections::hash_map::DefaultHasher::new();
            raw.hash(&mut raw_hash);
            validated.hash(&mut validated_hash);
            assert_eq!(raw_hash.finish(), validated_hash.finish());
        });
    }

    #[test]
    fn to_javascript_c() {
        test_with(|ctx| {
            let string = String::from_str(ctx.clone(), "foo")
                .unwrap()
                .to_cstring()
                .unwrap();
            let func: Function = ctx.eval("x =>  x + 'bar'").unwrap();
            let text: StdString = (string,).apply(&func).unwrap();
            assert_eq!(text, "foobar".to_string());

            let validated: CString<Utf8> = ctx.eval("'foo'").unwrap();
            let text: StdString = (&validated,).apply(&func).unwrap();
            assert_eq!(text, "foobar");
            let text: StdString = (validated,).apply(&func).unwrap();
            assert_eq!(text, "foobar");
        });
    }

    #[test]
    fn rope_string() {
        test_with(|ctx| {
            let val: Value = ctx
                .eval(
                    r#"
                    let s = "";
                    for (let i = 0; i < 10000; i++) s += "Line " + i + "\n";
                    s
                "#,
                )
                .unwrap();

            assert_eq!(val.type_of(), Type::String);
            assert!(val.is_string());
            assert!(val.as_string().is_some());

            let s: StdString = val.as_string().unwrap().to_string().unwrap();
            assert!(s.starts_with("Line 0\n"));
            assert!(s.contains("Line 999\n"));
            assert!(s.len() > 8000);
        });
    }
}
