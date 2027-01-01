//! Where the `lldb-dap` executable is.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The adapter to run: `configured`, then `PATH`, then the one of Xcode (`xcrun -f lldb-dap`).
/// The error is a text for the user and says how to install it.
///
/// A configured path that does not exist is an error, not a reason to take another adapter: the
/// user asked for exactly this one. Blocks (it runs `xcrun`).
pub fn find_adapter(configured: Option<&Path>) -> Result<PathBuf, String> {
    find_in(configured, std::env::var_os("PATH").as_deref(), xcode_adapter)
}

fn find_in(configured: Option<&Path>, path: Option<&OsStr>, xcode: impl Fn() -> Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(configured) = configured {
        return if is_executable(configured) {
            Ok(configured.to_path_buf())
        } else {
            Err(format!("The configured debug adapter {} is not an executable file.", configured.display()))
        };
    }
    let exe = format!("lldb-dap{}", std::env::consts::EXE_SUFFIX);
    path.into_iter()
        .flat_map(std::env::split_paths)
        // An empty entry means the current directory, which can be the user's repository.
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&exe))
        .find(|p| is_executable(p))
        .or_else(xcode)
        .ok_or_else(|| {
            let install = if cfg!(target_os = "macos") {
                "Install Xcode or its command line tools (run `xcode-select --install`)"
            } else {
                "Install LLVM and add its `lldb-dap` to PATH"
            };
            format!("The debug adapter `lldb-dap` was not found. {install}, or set the path to `lldb-dap` in the debug settings.")
        })
}

fn xcode_adapter() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let output = |program: &str, args: &[&str]| {
        let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
    };
    // Without developer tools `xcrun` opens an install dialog. `xcode-select -p` only fails.
    output("/usr/bin/xcode-select", &["-p"])?;
    output("/usr/bin/xcrun", &["-f", "lldb-dap"]).filter(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    #[cfg(unix)]
    let runnable = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runnable = true;
    meta.is_file() && runnable
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn executable(path: PathBuf) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn configured_then_path_then_xcode() {
        let tmp = tempfile::tempdir().unwrap();
        let own = executable(tmp.path().join("own/my-adapter"));
        let on_path = executable(tmp.path().join("bin/lldb-dap"));
        let xcode = tmp.path().join("xcode/lldb-dap");
        std::fs::create_dir(tmp.path().join("empty")).unwrap();
        let path = std::env::join_paths([tmp.path().join("empty"), tmp.path().join("bin")]).unwrap();

        assert_eq!(find_in(Some(&own), Some(&path), || None).unwrap(), own);
        assert_eq!(find_in(None, Some(&path), || Some(xcode.clone())).unwrap(), on_path);
        assert_eq!(find_in(None, Some(OsStr::new("")), || Some(xcode.clone())).unwrap(), xcode);
        assert_eq!(find_in(None, None, || Some(xcode.clone())).unwrap(), xcode);
    }

    #[test]
    fn a_missing_configured_adapter_is_not_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let error = find_in(Some(&tmp.path().join("nope")), None, || Some("other".into())).unwrap_err();
        assert!(error.contains("nope"), "{error}");
        // A directory is not an adapter either.
        assert!(find_in(Some(tmp.path()), None, || None).is_err());
    }

    #[test]
    fn a_file_without_the_executable_bit_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("lldb-dap"), "").unwrap();
        let error = find_in(None, Some(tmp.path().as_os_str()), || None).unwrap_err();
        assert!(error.contains("Install"), "{error}");
    }
}
