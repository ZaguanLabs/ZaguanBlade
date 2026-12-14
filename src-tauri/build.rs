fn main() {
    configure_fast_linux_linker();
    tauri_build::build()
}

fn is_executable(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[allow(clippy::disallowed_methods, clippy::disallowed_types)]
fn cc_supports_fuse_ld(linker: &str) -> bool {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return false;
    };
    let probe_bin = std::path::PathBuf::from(out_dir).join(format!(".zblade-linker-probe-{linker}"));
    let cc = std::env::var_os("CC").unwrap_or_else(|| std::ffi::OsString::from("cc"));

    let mut child = match Command::new(cc)
        .args(["-x", "c", "-", &format!("-fuse-ld={linker}"), "-o"])
        .arg(&probe_bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"int main(void) { return 0; }\n");
    }

    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    let _ = std::fs::remove_file(&probe_bin);
    ok
}

fn configure_fast_linux_linker() {
    println!("cargo:rerun-if-env-changed=PATH");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=ZBLADE_DISABLE_FAST_LINKER");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "linux" || target_env != "gnu" {
        return;
    }

    if let Ok(disabled) = std::env::var("ZBLADE_DISABLE_FAST_LINKER") {
        let val = disabled.trim();
        if !val.is_empty() && val != "0" && !val.eq_ignore_ascii_case("false") {
            return;
        }
    }

    let Some(path_var) = std::env::var_os("PATH") else {
        return;
    };

    let has_tool = |name: &str| {
        std::env::split_paths(&path_var).any(|dir| is_executable(&dir.join(name)))
    };

    if has_tool("mold") && cc_supports_fuse_ld("mold") {
        println!("cargo:rustc-link-arg=-fuse-ld=mold");
    } else if has_tool("ld.lld") && cc_supports_fuse_ld("lld") {
        println!("cargo:rustc-link-arg=-fuse-ld=lld");
    }
}
