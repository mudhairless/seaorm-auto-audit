//! `seaorm-auto-audit-check`: fail the build when audited tables are written in a way
//! that skips SeaORM's lifecycle hooks.
//!
//! ```text
//! seaorm-auto-audit-check [--allow <path>]... [--format text|json] [--version] <root>...
//! ```
//!
//! Every `<root>` is a directory (or file) to scan. `--allow` exempts a
//! directory, a file, or a bare file name such as `audit.rs`; it may be
//! repeated.
//!
//! Exit code 0 means clean, 1 means at least one forbidden call site was
//! found, 2 means the arguments made no sense or a root could not be
//! scanned (unreadable, or nothing in it to scan).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use seaorm_auto_audit::scan::Checker;

const USAGE: &str =
    "usage: seaorm-auto-audit-check [--allow <path>]... [--format text|json] [--version] <root>...";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Text,
    Json,
}

fn main() -> ExitCode {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut checker = Checker::new();
    let mut format = Format::Text;
    let mut args = std::env::args().skip(1);

    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--allow" => match args.next() {
                Some(path) => {
                    checker.allow(path);
                }
                None => {
                    eprintln!("error: --allow needs a path\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            "--format" => match args.next() {
                Some(value) => match value.as_str() {
                    "text" => format = Format::Text,
                    "json" => format = Format::Json,
                    other => {
                        eprintln!(
                            "error: unknown format `{other}` (expected `text` or `json`)\n{USAGE}"
                        );
                        return ExitCode::from(2);
                    }
                },
                None => {
                    eprintln!("error: --format needs a value\n{USAGE}");
                    return ExitCode::from(2);
                }
            },
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other if other.starts_with("--") => {
                eprintln!("error: unknown option `{other}`\n{USAGE}");
                return ExitCode::from(2);
            }
            other => roots.push(PathBuf::from(other)),
        }
    }

    if roots.is_empty() {
        print_error("nothing to scan", format);
        return ExitCode::from(2);
    }

    // A root that does not exist scans as zero files and zero violations,
    // which would pass a gate while checking nothing. Refuse it the way
    // "nothing to scan" is refused above.
    for root in &roots {
        if !root.exists() {
            let message = format!("`{}` does not exist", root.display());
            print_error(&message, format);
            return ExitCode::from(2);
        }
    }

    let mut violations = Vec::new();
    let mut checked_files: usize = 0;
    let mut unscannable = false;
    for root in &roots {
        match count_source_files(root) {
            Ok(count) => checked_files += count,
            Err(message) => {
                print_error(&message, format);
                unscannable = true;
                continue;
            }
        }
        match checker.scan(root) {
            Ok(found) => violations.extend(found),
            Err(error) => {
                print_error(&error.to_string(), format);
                unscannable = true;
            }
        }
    }
    if unscannable {
        return ExitCode::from(2);
    }

    match format {
        Format::Text => {
            if violations.is_empty() {
                return ExitCode::SUCCESS;
            }

            eprintln!(
                "seaorm-auto-audit-check: {} forbidden write site(s):",
                violations.len()
            );
            for violation in &violations {
                eprintln!("  {violation}");
            }
            eprintln!(
                "\nAudited tables are written with ActiveModel methods (insert, update, save, delete) \
                 inside a transaction."
            );

            ExitCode::FAILURE
        }
        Format::Json => {
            let object = serde_json::json!({
                "violations": violations.iter().map(|violation| {
                    serde_json::json!({
                        "path": violation.path.display().to_string(),
                        "line": violation.line,
                        "pattern": violation.pattern,
                        "text": violation.text,
                    })
                }).collect::<Vec<_>>(),
                "checked_files": checked_files,
            });
            println!(
                "{}",
                serde_json::to_string(&object).expect("JSON serialization should not fail")
            );
            if violations.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn print_error(message: &str, format: Format) {
    match format {
        Format::Text => eprintln!("error: {message}\n{USAGE}"),
        Format::Json => {
            let object = serde_json::json!({ "error": message });
            eprintln!(
                "{}",
                serde_json::to_string(&object).expect("JSON serialization should not fail")
            );
        }
    }
}

/// Count Rust source files under `root`, using the same walk rules as the
/// checker (skip hidden directories, `target`, `node_modules`, and symlinks).
fn count_source_files(root: &Path) -> Result<usize, String> {
    if root.is_file() {
        return Ok(
            if root.extension().is_some_and(|extension| extension == "rs") {
                1
            } else {
                0
            },
        );
    }

    let mut count = 0usize;
    let entries = std::fs::read_dir(root)
        .map_err(|error| format!("could not read `{}`: {error}", root.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("could not read `{}`: {error}", root.display()))?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if file_type.is_dir() {
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            count += count_source_files(&path)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            count += 1;
        }
    }
    Ok(count)
}
