//! `#[machine]`: see `opon_vm::machine`.
//!
//! It only puts `extern "..."` before `fn`, which `macro_rules!` could do as
//! well, but not without wrapping whole functions in a macro call.

use proc_macro::{Delimiter, Group, Ident, Literal, Punct, Spacing, Span, TokenStream, TokenTree};

/// Gives a function the calling convention that machine code uses: System V
/// on all x86-64 systems, Windows included, and the system's own elsewhere.
#[proc_macro_attribute]
pub fn machine(_: TokenStream, item: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = item.into_iter().collect();
    let is = |token: &TokenTree, word: &str| matches!(token, TokenTree::Ident(i) if i.to_string() == word);
    let Some(at) = tokens.iter().position(|t| is(t, "fn")) else {
        return error("#[machine] is for functions");
    };
    if tokens[..at].iter().any(|t| is(t, "extern")) {
        return error("#[machine] chooses the calling convention itself");
    }
    // A macro does not know what it compiles for, so this makes both.
    let mut out = TokenStream::new();
    for (condition, convention) in [
        ("target_arch = \"x86_64\"", "sysv64"),
        ("not(target_arch = \"x86_64\")", "C"),
    ] {
        let condition: TokenStream = condition.parse().expect("these are tokens");
        let mut cfg = TokenStream::from(TokenTree::from(ident("cfg")));
        cfg.extend([group(Delimiter::Parenthesis, condition)]);
        out.extend([
            Punct::new('#', Spacing::Alone).into(),
            group(Delimiter::Bracket, cfg),
        ]);
        out.extend(tokens[..at].iter().cloned());
        out.extend([
            ident("extern").into(),
            TokenTree::from(Literal::string(convention)),
        ]);
        out.extend(tokens[at..].iter().cloned());
    }
    out
}

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}
fn group(delimiter: Delimiter, inner: TokenStream) -> TokenTree {
    Group::new(delimiter, inner).into()
}
fn error(message: &str) -> TokenStream {
    format!("compile_error!({message:?});")
        .parse()
        .expect("these are tokens")
}
