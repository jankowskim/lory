//! `lory doctor` — diagnose the health of a Lory installation.
//!
//! Checks git repo, .lory/ directory, index freshness, and MCP server
//! availability. Reports issues and recommends fixes.

use std::path::{Path, PathBuf};

use clap::Args as ClapArgs;

use lory_core::git::parser::GitParser;
use lory_core::index::store::IndexStore;

#[derive(Debug, ClapArgs)]
pub struct Args;

struct Check {
    name: &'static str,
    status: CheckStatus,
    detail: String,
}

enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

impl Check {
    fn symbol(&self) -> &'static str {
        match self.status {
            CheckStatus::Ok => "ok",
            CheckStatus::Warn => "!!", // warning
            CheckStatus::Fail => "FAIL",
        }
    }
}

pub fn run(_args: &Args) -> Result<(), lory_core::LoryError> {
    let mut checks: Vec<Check> = Vec::new();
    let mut next_steps: Vec<String> = Vec::new();

    // 1. Check git repo
    let cwd = std::env::current_dir().map_err(lory_core::git::GitError::Io)?;
    let (repo_root, parser) = if let Ok(p) = GitParser::open(&cwd) {
        let root = p.workdir()?;
        checks.push(Check {
            name: "Git repository",
            status: CheckStatus::Ok,
            detail: format!("{}", root.display()),
        });
        (root, Some(p))
    } else {
        checks.push(Check {
            name: "Git repository",
            status: CheckStatus::Fail,
            detail: "not inside a git repository".into(),
        });
        next_steps.push("Run `git init` to create a repository.".into());
        print_report(&checks, &next_steps);
        return Ok(());
    };

    let lory_dir = repo_root.join(".lory");

    // 2. Check .lory/ directory
    if lory_dir.is_dir() {
        checks.push(Check {
            name: ".lory/ directory",
            status: CheckStatus::Ok,
            detail: "exists".into(),
        });
    } else {
        checks.push(Check {
            name: ".lory/ directory",
            status: CheckStatus::Fail,
            detail: "missing".into(),
        });
        next_steps.push("Run `lory init` to initialize.".into());
        print_report(&checks, &next_steps);
        return Ok(());
    }

    // 3–6: Detailed checks
    check_manifest(&lory_dir, &mut checks, &mut next_steps);
    check_index(&lory_dir, parser.as_ref(), &mut checks, &mut next_steps);
    check_mcp_binary(&mut checks, &mut next_steps);
    check_gitignore(&repo_root, &mut checks, &mut next_steps);

    print_report(&checks, &next_steps);
    Ok(())
}

fn check_manifest(lory_dir: &Path, checks: &mut Vec<Check>, next_steps: &mut Vec<String>) {
    let manifest_path = lory_dir.join("manifest.json");
    if manifest_path.is_file() {
        match std::fs::read_to_string(&manifest_path) {
            Ok(content) => match serde_json::from_str::<serde_json::Value>(&content) {
                Ok(val) => {
                    let version = val["version"].as_str().unwrap_or("unknown");
                    checks.push(Check {
                        name: "manifest.json",
                        status: CheckStatus::Ok,
                        detail: format!("version {version}"),
                    });
                }
                Err(e) => {
                    checks.push(Check {
                        name: "manifest.json",
                        status: CheckStatus::Fail,
                        detail: format!("invalid JSON: {e}"),
                    });
                    next_steps.push("Run `lory init` to regenerate manifest.json.".into());
                }
            },
            Err(e) => {
                checks.push(Check {
                    name: "manifest.json",
                    status: CheckStatus::Fail,
                    detail: format!("cannot read: {e}"),
                });
            }
        }
    } else {
        checks.push(Check {
            name: "manifest.json",
            status: CheckStatus::Warn,
            detail: "missing (run `lory init` to create)".into(),
        });
        next_steps.push("Run `lory init` to create manifest.json.".into());
    }
}

fn check_index(
    lory_dir: &Path,
    parser: Option<&GitParser>,
    checks: &mut Vec<Check>,
    next_steps: &mut Vec<String>,
) {
    let index_path = lory_dir.join("index.db");
    if !index_path.is_file() {
        checks.push(Check {
            name: "Index",
            status: CheckStatus::Fail,
            detail: "index.db missing".into(),
        });
        next_steps.push("Run `lory init` to create the index.".into());
        return;
    }

    let store = match IndexStore::open_or_create(lory_dir) {
        Ok(s) => s,
        Err(e) => {
            checks.push(Check {
                name: "Index",
                status: CheckStatus::Fail,
                detail: format!("cannot open: {e}"),
            });
            next_steps.push("Run `lory init --rebuild` to recreate the index.".into());
            return;
        }
    };

    let atom_count = store.atom_count().unwrap_or(0);
    match store.get_sync_state() {
        Ok(Some(state)) => {
            let head = parser.and_then(|p| p.head_commit_hash().ok()).flatten();
            let is_current = head.as_ref().is_some_and(|h| *h == state.last_commit);
            let short = &state.last_commit[..7.min(state.last_commit.len())];
            if is_current {
                checks.push(Check {
                    name: "Index",
                    status: CheckStatus::Ok,
                    detail: format!("{atom_count} atoms, up to date ({short})"),
                });
            } else {
                checks.push(Check {
                    name: "Index",
                    status: CheckStatus::Warn,
                    detail: format!("{atom_count} atoms, stale (last sync: {short})"),
                });
                next_steps.push("Run `lory init` or any query command to update the index.".into());
            }
        }
        Ok(None) => {
            checks.push(Check {
                name: "Index",
                status: CheckStatus::Warn,
                detail: "exists but never synced".into(),
            });
            next_steps.push("Run `lory init` to populate the index.".into());
        }
        Err(e) => {
            checks.push(Check {
                name: "Index",
                status: CheckStatus::Fail,
                detail: format!("error reading sync state: {e}"),
            });
            next_steps.push("Run `lory init --rebuild` to recreate the index.".into());
        }
    }
}

fn check_mcp_binary(checks: &mut Vec<Check>, next_steps: &mut Vec<String>) {
    if find_mcp_binary() {
        checks.push(Check {
            name: "MCP server",
            status: CheckStatus::Ok,
            detail: "lory-mcp found in PATH".into(),
        });
    } else {
        checks.push(Check {
            name: "MCP server",
            status: CheckStatus::Warn,
            detail: "lory-mcp not found in PATH".into(),
        });
        next_steps.push(
            "Install lory-mcp or use `lory mcp` (if available) for MCP server support.".into(),
        );
    }
}

fn check_gitignore(repo_root: &Path, checks: &mut Vec<Check>, next_steps: &mut Vec<String>) {
    let gitignore_path = repo_root.join(".gitignore");
    if gitignore_path.is_file() {
        let content = std::fs::read_to_string(&gitignore_path).unwrap_or_default();
        if content
            .lines()
            .any(|l| covers_lory_index_db(l.trim()))
        {
            checks.push(Check {
                name: ".gitignore",
                status: CheckStatus::Ok,
                detail: ".lory/index.db is ignored".into(),
            });
        } else {
            checks.push(Check {
                name: ".gitignore",
                status: CheckStatus::Warn,
                detail: ".lory/index.db not in .gitignore".into(),
            });
            next_steps.push("Run `lory init` to add .lory/index.db to .gitignore.".into());
        }
    } else {
        checks.push(Check {
            name: ".gitignore",
            status: CheckStatus::Warn,
            detail: "no .gitignore file found".into(),
        });
        next_steps.push("Run `lory init` to create .gitignore with .lory/index.db entry.".into());
    }
}

/// Returns `true` if the gitignore pattern covers `.lory/index.db`.
///
/// Recognises the exact entry as well as broader patterns that subsume it:
/// `.lory/`, `.lory`, `.lory/*`, `.lory/**`, and `*.db`.
fn covers_lory_index_db(pattern: &str) -> bool {
    matches!(
        pattern,
        ".lory/index.db" | ".lory/" | ".lory" | ".lory/*" | "*.db" | ".lory/**"
    )
}

fn find_mcp_binary() -> bool {
    which("lory-mcp").is_some()
}

/// Simple `which`-style lookup in PATH.
fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_lory_index_db_exact() {
        assert!(covers_lory_index_db(".lory/index.db"));
    }

    #[test]
    fn covers_lory_index_db_directory() {
        assert!(covers_lory_index_db(".lory/"));
    }

    #[test]
    fn covers_lory_index_db_star() {
        assert!(covers_lory_index_db(".lory/*"));
    }

    #[test]
    fn covers_lory_index_db_bare() {
        assert!(covers_lory_index_db(".lory"));
    }

    #[test]
    fn covers_lory_index_db_glob_db() {
        assert!(covers_lory_index_db("*.db"));
    }

    #[test]
    fn covers_lory_index_db_recursive() {
        assert!(covers_lory_index_db(".lory/**"));
    }

    #[test]
    fn covers_lory_index_db_unrelated() {
        assert!(!covers_lory_index_db("target/"));
    }
}

fn print_report(checks: &[Check], next_steps: &[String]) {
    println!("Lory Doctor");
    println!();
    for check in checks {
        println!(
            "  [{:>4}] {} — {}",
            check.symbol(),
            check.name,
            check.detail
        );
    }

    if next_steps.is_empty() {
        println!();
        println!("Everything looks good!");
    } else {
        println!();
        println!("Recommended next steps:");
        for step in next_steps {
            println!("  - {step}");
        }
    }
}
