use std::io::{self, Write};

use cerno_kernel::diag::DiagCode;

/// Single authorized stdout writer in the workspace.
pub fn write_stdout_line(line: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()
}

/// Single authorized stderr writer: accepts ONLY compile-time `DiagCode`, preventing untrusted
/// source text or provider bodies from reaching stderr (`jigu` regex safety).
pub fn emit_diag(code: DiagCode) {
    // Best-effort diagnostic write; stderr may be closed in detached or piped runs.
    if writeln!(io::stderr().lock(), "{}", code.as_static_str()).is_err() {}
}
