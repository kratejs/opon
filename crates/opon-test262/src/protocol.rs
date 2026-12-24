//! Messages between runner and worker. The crate docs define their meaning.

use std::io::{self, Read, Write};

use crate::json::{self, Json};

/// Frames above this are taken for garbage on stdout.
pub const MAX_FRAME: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Script,
    Module,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub path: String,
    pub kind: Kind,
    pub strict: bool,
    pub is_async: bool,
    pub raw: bool,
    pub includes: Vec<String>,
    pub can_block: bool,
}

/// How far a test got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Parse,
    Resolution,
    Runtime,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Parse => "parse",
            Outcome::Resolution => "resolution",
            Outcome::Runtime => "runtime",
        }
    }

    pub fn from_name(name: &str) -> Option<Outcome> {
        [
            Outcome::Ok,
            Outcome::Parse,
            Outcome::Resolution,
            Outcome::Runtime,
        ]
        .into_iter()
        .find(|o| o.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub outcome: Outcome,
    pub error_name: Option<String>,
    pub message: Option<String>,
    pub printed: Vec<String>,
}

impl Request {
    pub fn encode(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\"path\":");
        json::write_str(&mut out, &self.path);
        out.push_str(match self.kind {
            Kind::Script => ",\"kind\":\"script\"",
            Kind::Module => ",\"kind\":\"module\"",
        });
        for (key, value) in [
            ("strict", self.strict),
            ("async", self.is_async),
            ("raw", self.raw),
            ("can_block", self.can_block),
        ] {
            out.push_str(&format!(",\"{key}\":{value}"));
        }
        out.push_str(",\"includes\":");
        json::write_strs(&mut out, &self.includes);
        out.push('}');
        out
    }

    pub fn decode(text: &str) -> Result<Request, String> {
        let v = Json::parse(text)?;
        let flag = |key: &str| {
            v.get(key)
                .and_then(Json::as_bool)
                .ok_or_else(|| format!("request without boolean '{key}'"))
        };
        Ok(Request {
            path: v
                .get("path")
                .and_then(Json::as_str)
                .ok_or("request without 'path'")?
                .to_owned(),
            kind: match v.get("kind").and_then(Json::as_str) {
                Some("script") => Kind::Script,
                Some("module") => Kind::Module,
                _ => return Err("request without a valid 'kind'".to_owned()),
            },
            strict: flag("strict")?,
            is_async: flag("async")?,
            raw: flag("raw")?,
            includes: strings(&v, "includes")?,
            can_block: flag("can_block")?,
        })
    }
}

impl Response {
    pub fn encode(&self) -> String {
        let mut out = format!("{{\"outcome\":\"{}\"", self.outcome.name());
        for (key, value) in [("error_name", &self.error_name), ("message", &self.message)] {
            out.push_str(&format!(",\"{key}\":"));
            match value {
                Some(s) => json::write_str(&mut out, s),
                None => out.push_str("null"),
            }
        }
        out.push_str(",\"printed\":");
        json::write_strs(&mut out, &self.printed);
        out.push('}');
        out
    }

    pub fn decode(text: &str) -> Result<Response, String> {
        let v = Json::parse(text)?;
        let optional = |key: &str| match v.get(key) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(format!("'{key}' is neither a string nor null")),
        };
        Ok(Response {
            outcome: v
                .get("outcome")
                .and_then(Json::as_str)
                .and_then(Outcome::from_name)
                .ok_or("response without a valid 'outcome'")?,
            error_name: optional("error_name")?,
            message: optional("message")?,
            printed: strings(&v, "printed")?,
        })
    }
}

fn strings(v: &Json, key: &str) -> Result<Vec<String>, String> {
    v.get(key)
        .and_then(Json::as_array)
        .and_then(|items| {
            items
                .iter()
                .map(|i| i.as_str().map(str::to_owned))
                .collect()
        })
        .ok_or_else(|| format!("'{key}' is not an array of strings"))
}

/// Writes one frame with a single `write` call and flushes.
pub fn write_frame(out: &mut impl Write, payload: &str) -> io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut frame = Vec::with_capacity(payload.len() + 4);
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(payload.as_bytes());
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one frame, blocking. `None` at the end of input. For workers.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<String>> {
    let mut len = [0; 4];
    match input.read_exact(&mut len) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    let mut payload = vec![0; u32::from_le_bytes(len) as usize];
    input.read_exact(&mut payload)?;
    String::from_utf8(payload)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Looks for a complete frame in the bytes received so far. As there is one
/// response per request, anything after it is an error.
pub fn split_frame(bytes: &[u8]) -> Result<Option<&[u8]>, String> {
    let Some((len, rest)) = bytes.split_first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(*len) as usize;
    if len > MAX_FRAME {
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(80)]);
        return Err(format!("stdout does not hold a frame: {text:?}"));
    }
    match rest.len() {
        n if n < len => Ok(None),
        n if n == len => Ok(Some(rest)),
        _ => Err("stdout holds more than one frame for a request".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Request {
        Request {
            path: "/t/a \"b\".js".to_owned(),
            kind: Kind::Module,
            strict: false,
            is_async: true,
            raw: false,
            includes: vec!["/h/assert.js".to_owned(), "/h/sta.js".to_owned()],
            can_block: true,
        }
    }

    #[test]
    fn request_round_trip() {
        assert_eq!(Request::decode(&request().encode()), Ok(request()));
    }

    #[test]
    fn response_round_trip() {
        let response = Response {
            outcome: Outcome::Resolution,
            error_name: Some("SyntaxError".to_owned()),
            message: None,
            printed: vec!["a\nb".to_owned()],
        };
        assert_eq!(Response::decode(&response.encode()), Ok(response));
    }

    #[test]
    fn response_in_any_order_and_spacing() {
        let text = r#"{ "printed": [], "x": 1, "message": "m", "outcome": "ok" }"#;
        let response = Response::decode(text).unwrap();
        assert_eq!(response.outcome, Outcome::Ok);
        assert_eq!(response.error_name, None);
        assert_eq!(response.message.as_deref(), Some("m"));
    }

    #[test]
    fn bad_responses() {
        for text in [
            "{}",
            r#"{"outcome":"fine","printed":[]}"#,
            r#"{"outcome":"ok"}"#,
            r#"{"outcome":"ok","printed":[1]}"#,
            r#"{"outcome":"ok","printed":[],"message":1}"#,
        ] {
            assert!(Response::decode(text).is_err(), "{text}");
        }
    }

    #[test]
    fn frames() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, "héllo").unwrap();
        assert_eq!(bytes[..4], [6, 0, 0, 0]);
        for cut in 0..bytes.len() {
            assert_eq!(split_frame(&bytes[..cut]), Ok(None));
        }
        assert_eq!(split_frame(&bytes), Ok(Some("héllo".as_bytes())));

        let mut two = bytes.clone();
        write_frame(&mut two, "").unwrap();
        assert!(split_frame(&two).is_err());
        let mut input = &two[..];
        assert_eq!(read_frame(&mut input).unwrap().as_deref(), Some("héllo"));
        assert_eq!(read_frame(&mut input).unwrap().as_deref(), Some(""));
        assert_eq!(read_frame(&mut input).unwrap(), None);

        assert!(split_frame(b"hello, world").is_err());
    }
}
