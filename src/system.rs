use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Checks whether an executable is available through the current PATH.
pub(crate) fn command_exists(command: &str) -> bool {
    if command.trim().is_empty() {
        return false;
    }

    let path = Path::new(command);
    if path.is_absolute() || path.components().count() > 1 {
        return is_executable(path);
    }

    let Some(search_path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&search_path)
        .any(|directory| is_executable(&directory.join(command)))
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::command_exists;

    #[test]
    fn finds_shell_and_standard_commands() {
        assert!(command_exists("sh"));
    }

    #[test]
    fn rejects_missing_commands() {
        assert!(!command_exists("xkeen-sub-command-that-does-not-exist"));
    }

    #[test]
    fn rejects_shell_metacharacters_without_interpreting_them() {
        assert!(!command_exists("sh; touch /tmp/xkeen-sub-injected"));
    }
}
