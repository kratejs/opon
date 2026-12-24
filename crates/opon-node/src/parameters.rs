/// The parameters of the function around a module. `build.rs` compiles with
/// them, and `builtins.rs` calls with what they name.
pub fn parameters(id: &str) -> &'static str {
    if id == "internal/bootstrap/realm" {
        "process, getLinkedBinding, getInternalBinding, primordials"
    } else if id.starts_with("internal/per_context/") {
        "exports, primordials, privateSymbols, perIsolateSymbols"
    } else if id.starts_with("internal/main/") || id.starts_with("internal/bootstrap/") {
        "process, require, internalBinding, primordials"
    } else {
        "exports, require, module, process, internalBinding, primordials"
    }
}
