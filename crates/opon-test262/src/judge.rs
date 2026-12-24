//! Deciding whether a test passed.

use crate::frontmatter::Metadata;
use crate::protocol::{Outcome, Response};

pub const ASYNC_COMPLETE: &str = "Test262:AsyncTestComplete";
pub const ASYNC_FAILURE: &str = "Test262:AsyncTestFailure:";

/// `Err` holds the reason for the failure.
pub fn judge(meta: &Metadata, response: &Response) -> Result<(), String> {
    let error = || {
        let name = response.error_name.as_deref().unwrap_or("(no constructor)");
        match response.message.as_deref() {
            None | Some("") => name.to_owned(),
            Some(message) => format!("{name}: {message}"),
        }
    };
    if let Some(negative) = &meta.negative {
        let expected = format!("expected {} ({})", negative.error, negative.phase.name());
        if response.outcome == Outcome::Ok {
            return Err(format!("{expected} but nothing was thrown"));
        }
        if response.outcome != negative.phase
            || response.error_name.as_deref() != Some(&negative.error)
        {
            let phase = response.outcome.name();
            return Err(format!("{expected} but got ({phase}) {}", error()));
        }
        return Ok(());
    }
    match response.outcome {
        Outcome::Ok => {}
        Outcome::Runtime => return Err(error()),
        phase => return Err(format!("({}) {}", phase.name(), error())),
    }
    if meta.flags.is_async {
        // A failure counts even if completion was reported as well.
        let failure = response
            .printed
            .iter()
            .find_map(|line| line.strip_prefix(ASYNC_FAILURE));
        if let Some(failure) = failure {
            return Err(failure.trim().to_owned());
        }
        if !response.printed.iter().any(|line| line == ASYNC_COMPLETE) {
            return Err("async test never called $DONE".to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontmatter::parse;

    fn check(yaml: &str, outcome: Outcome, name: &str, printed: &[&str]) -> Result<(), String> {
        let meta = parse(&format!("/*---\n{yaml}\n---*/")).unwrap();
        let response = Response {
            outcome,
            error_name: (!name.is_empty()).then(|| name.to_owned()),
            message: (!name.is_empty()).then(|| "m".to_owned()),
            printed: printed.iter().map(|s| (*s).to_owned()).collect(),
        };
        judge(&meta, &response)
    }

    #[test]
    fn positive() {
        assert_eq!(check("", Outcome::Ok, "", &[]), Ok(()));
        assert_eq!(
            check("", Outcome::Runtime, "TypeError", &[]),
            Err("TypeError: m".to_owned())
        );
        assert_eq!(
            check("", Outcome::Parse, "SyntaxError", &[]),
            Err("(parse) SyntaxError: m".to_owned())
        );
    }

    #[test]
    fn negative() {
        let yaml = "negative:\n  phase: parse\n  type: SyntaxError";
        assert_eq!(check(yaml, Outcome::Parse, "SyntaxError", &[]), Ok(()));
        assert!(check(yaml, Outcome::Ok, "", &[]).is_err());
        assert!(check(yaml, Outcome::Runtime, "SyntaxError", &[]).is_err());
        assert!(check(yaml, Outcome::Resolution, "SyntaxError", &[]).is_err());
        assert!(check(yaml, Outcome::Parse, "ReferenceError", &[]).is_err());
        assert!(check(yaml, Outcome::Parse, "", &[]).is_err());
    }

    #[test]
    fn asynchronous() {
        let run = |printed: &[&str]| check("flags: [async]", Outcome::Ok, "", printed);
        assert_eq!(run(&["x", ASYNC_COMPLETE]), Ok(()));
        assert!(run(&[]).is_err());
        assert!(run(&["Test262:AsyncTestCompleted"]).is_err());
        let failure = "Test262:AsyncTestFailure:TypeError: x";
        assert_eq!(run(&[failure]), Err("TypeError: x".to_owned()));
        assert!(run(&[ASYNC_COMPLETE, failure]).is_err());
        assert!(check("flags: [async]", Outcome::Runtime, "E", &[ASYNC_COMPLETE]).is_err());
    }
}
