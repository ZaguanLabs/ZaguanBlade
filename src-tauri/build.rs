fn main() {
    configure_fast_linux_linker();
    tauri_build::build()
}

fn configure_fast_linux_linker() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "linux" || target_env != "gnu" {
        return;
    }

    let Some(path_var) = std::env::var_os("PATH") else {
        return;
    };

    let has_tool = |name: &str| {
        std::env::split_paths(&path_var).any(|dir| dir.join(name).is_file())
    };

    if has_tool("mold") {
        println!("cargo:rustc-link-arg=-fuse-ld=mold");
    } else if has_tool("ld.lld") {
        println!("cargo:rustc-link-arg=-fuse-ld=lld");
    }
}
