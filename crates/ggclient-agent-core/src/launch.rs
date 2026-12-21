//! Shell-free launch argument parsing, local install validation, and the
//! process launcher abstraction. Nothing here logs or returns filesystem paths.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MAX_LAUNCH_ARGS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub game_id: String,
    pub exe_path: PathBuf,
    pub args: Vec<String>,
    pub working_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchReceipt {
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    Spawn { kind: String },
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Spawn { kind } => write!(f, "failed to spawn game process ({kind})"),
        }
    }
}

impl std::error::Error for LaunchError {}

pub trait GameLauncher: Send + Sync {
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchReceipt, LaunchError>;
}

/// Spawns the approved executable directly (never through a shell), detached
/// in its own process group, with standard streams discarded. The child is
/// never waited on.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLauncher;

impl GameLauncher for SystemLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchReceipt, LaunchError> {
        let mut command = Command::new(&spec.exe_path);
        command.args(&spec.args);
        if let Some(working_dir) = &spec.working_dir {
            command.current_dir(working_dir);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
        }
        let child = command.spawn().map_err(|err| LaunchError::Spawn {
            kind: format!("{:?}", err.kind()),
        })?;
        Ok(LaunchReceipt {
            pid: Some(child.id()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchArgsError {
    NulByte,
    UnterminatedQuote,
    TooManyArgs,
}

impl fmt::Display for LaunchArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchArgsError::NulByte => write!(f, "launch arguments contain a NUL byte"),
            LaunchArgsError::UnterminatedQuote => {
                write!(f, "launch arguments contain an unterminated quote")
            }
            LaunchArgsError::TooManyArgs => {
                write!(f, "launch arguments exceed {MAX_LAUNCH_ARGS} items")
            }
        }
    }
}

impl std::error::Error for LaunchArgsError {}

/// Tokenizes the cached launch-argument string without invoking a shell.
///
/// Whitespace separates arguments. Single and double quotes group text and
/// may begin mid-token. A backslash escapes only a following quote or
/// whitespace; any other backslash is kept literally (for Windows paths).
pub fn parse_launch_args(raw: Option<&str>) -> Result<Vec<String>, LaunchArgsError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.contains('\0') {
        return Err(LaunchArgsError::NulByte);
    }

    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some(next) if next == '\'' || next == '"' || next.is_whitespace() => {
                    current.push(next);
                    in_token = true;
                    chars.next();
                }
                _ => {
                    current.push('\\');
                    in_token = true;
                }
            }
            continue;
        }

        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
            in_token = true;
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    push_arg(&mut args, &mut current)?;
                    in_token = false;
                }
            }
            _ => {
                current.push(ch);
                in_token = true;
            }
        }
    }

    if quote.is_some() {
        return Err(LaunchArgsError::UnterminatedQuote);
    }
    if in_token {
        push_arg(&mut args, &mut current)?;
    }
    Ok(args)
}

fn push_arg(args: &mut Vec<String>, current: &mut String) -> Result<(), LaunchArgsError> {
    if args.len() >= MAX_LAUNCH_ARGS {
        return Err(LaunchArgsError::TooManyArgs);
    }
    args.push(std::mem::take(current));
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallCheck {
    Valid {
        exe_path: PathBuf,
        working_dir: Option<PathBuf>,
    },
    Missing,
    Invalid,
}

/// Validates the cached executable and optional working directory using only
/// local filesystem metadata. Blank or relative paths are invalid.
pub fn check_install(exe_path: Option<&str>, working_dir: Option<&str>) -> InstallCheck {
    let exe_raw = match exe_path.map(str::trim) {
        Some(value) if !value.is_empty() => value,
        _ => return InstallCheck::Invalid,
    };
    let exe = PathBuf::from(exe_raw);
    if !exe.is_absolute() {
        return InstallCheck::Invalid;
    }
    match fs::metadata(Path::new(&exe)) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return InstallCheck::Invalid,
        Err(err) if err.kind() == ErrorKind::NotFound => return InstallCheck::Missing,
        Err(_) => return InstallCheck::Invalid,
    }

    let dir = match working_dir.map(str::trim) {
        None => None,
        Some("") => None,
        Some(value) => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return InstallCheck::Invalid;
            }
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return InstallCheck::Invalid,
                Err(err) if err.kind() == ErrorKind::NotFound => return InstallCheck::Missing,
                Err(_) => return InstallCheck::Invalid,
            }
            Some(path)
        }
    };

    InstallCheck::Valid {
        exe_path: exe,
        working_dir: dir,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::{
        check_install, parse_launch_args, InstallCheck, LaunchArgsError, LaunchError,
        SystemLauncher, MAX_LAUNCH_ARGS,
    };

    #[test]
    fn launch_args_handle_none_whitespace_and_quotes() {
        assert_eq!(parse_launch_args(None).unwrap(), Vec::<String>::new());
        assert_eq!(
            parse_launch_args(Some("   \t ")).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_launch_args(Some("  --fullscreen   -x  1  ")).unwrap(),
            vec!["--fullscreen", "-x", "1"]
        );
        assert_eq!(
            parse_launch_args(Some("--name=\"hello world\" 'two words'")).unwrap(),
            vec!["--name=hello world", "two words"]
        );
        // Quotes can start/end mid-token and the other quote stays literal.
        assert_eq!(
            parse_launch_args(Some("pre\"mid dle\"post 'say \"hi\"'")).unwrap(),
            vec!["premid dlepost", "say \"hi\""]
        );
        // Empty quoted arguments are preserved.
        assert_eq!(
            parse_launch_args(Some("a \"\" b ''")).unwrap(),
            vec!["a", "", "b", ""]
        );
    }

    #[test]
    fn launch_args_backslashes_are_shell_free() {
        assert_eq!(
            parse_launch_args(Some("foo\\ bar \"escaped \\\"quote\\\"\"")).unwrap(),
            vec!["foo bar", "escaped \"quote\""]
        );
        // Backslashes before ordinary characters remain literal for Windows paths.
        assert_eq!(
            parse_launch_args(Some(
                "\"C:\\Program Files\\Game\\game.exe\" --data C:\\Games\\Data"
            ))
            .unwrap(),
            vec![
                "C:\\Program Files\\Game\\game.exe",
                "--data",
                "C:\\Games\\Data"
            ]
        );
        assert_eq!(parse_launch_args(Some("tail\\")).unwrap(), vec!["tail\\"]);
    }

    #[test]
    fn launch_args_reject_nul_unterminated_and_too_many() {
        assert_eq!(
            parse_launch_args(Some("--ok\0bad")),
            Err(LaunchArgsError::NulByte)
        );
        assert_eq!(
            parse_launch_args(Some("'unterminated")),
            Err(LaunchArgsError::UnterminatedQuote)
        );
        assert_eq!(
            parse_launch_args(Some("\"unterminated")),
            Err(LaunchArgsError::UnterminatedQuote)
        );

        let max = vec!["x"; MAX_LAUNCH_ARGS].join(" ");
        assert_eq!(parse_launch_args(Some(&max)).unwrap().len(), 64);
        let too_many = vec!["x"; MAX_LAUNCH_ARGS + 1].join(" ");
        assert_eq!(
            parse_launch_args(Some(&too_many)),
            Err(LaunchArgsError::TooManyArgs)
        );
    }

    #[test]
    fn check_install_classifies_paths_and_directories() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        let subdir = dir.path().join("data");
        let plain_file = dir.path().join("not-a-dir");
        fs::write(&exe, b"stub").unwrap();
        fs::create_dir(&subdir).unwrap();
        fs::write(&plain_file, b"file").unwrap();

        let exe_str = exe.to_string_lossy().into_owned();
        let subdir_str = subdir.to_string_lossy().into_owned();
        let plain_file_str = plain_file.to_string_lossy().into_owned();
        let missing_exe = dir
            .path()
            .join("missing.exe")
            .to_string_lossy()
            .into_owned();
        let missing_dir = dir
            .path()
            .join("missing-dir")
            .to_string_lossy()
            .into_owned();

        assert_eq!(check_install(None, None), InstallCheck::Invalid);
        assert_eq!(
            check_install(Some("  "), Some(&subdir_str)),
            InstallCheck::Invalid
        );
        assert_eq!(
            check_install(Some("relative/game.exe"), None),
            InstallCheck::Invalid
        );
        assert_eq!(
            check_install(Some(&missing_exe), None),
            InstallCheck::Missing
        );
        assert_eq!(
            check_install(Some(&subdir_str), None),
            InstallCheck::Invalid
        );
        assert_eq!(
            check_install(Some(&exe_str), Some("relative-dir")),
            InstallCheck::Invalid
        );
        assert_eq!(
            check_install(Some(&exe_str), Some(&missing_dir)),
            InstallCheck::Missing
        );
        assert_eq!(
            check_install(Some(&exe_str), Some(&plain_file_str)),
            InstallCheck::Invalid
        );

        let trimmed_exe = format!("  {exe_str}  ");
        let trimmed_dir = format!("\t{subdir_str} ");
        assert_eq!(
            check_install(Some(&trimmed_exe), Some(&trimmed_dir)),
            InstallCheck::Valid {
                exe_path: exe.clone(),
                working_dir: Some(subdir.clone())
            }
        );
        assert_eq!(
            check_install(Some(&exe_str), Some("  ")),
            InstallCheck::Valid {
                exe_path: exe.clone(),
                working_dir: None
            }
        );
        assert_eq!(
            check_install(Some(&exe_str), None),
            InstallCheck::Valid {
                exe_path: exe,
                working_dir: None
            }
        );
    }

    #[test]
    fn launch_error_display_never_contains_paths() {
        let err = LaunchError::Spawn {
            kind: "NotFound".into(),
        };
        let text = err.to_string();
        assert!(text.contains("NotFound"));
        assert!(!text.contains('/') && !text.contains('\\'));
        // SystemLauncher is a default-constructible unit struct.
        let _launcher = SystemLauncher;
    }
}
