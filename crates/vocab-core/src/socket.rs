use std::path::{Path, PathBuf};

pub fn resolve_socket_path(explicit: Option<&Path>) -> PathBuf {
    explicit.map_or_else(default_socket_path, Path::to_path_buf)
}

pub fn default_socket_path() -> PathBuf {
    if let Ok(env) = std::env::var("KONYAC_VOCABD_SOCKET")
        && !env.trim().is_empty()
    {
        return PathBuf::from(env.trim());
    }
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("konyac-vocabd").join("vocabd.sock");
    }
    unsafe extern "C" {
        fn geteuid() -> std::ffi::c_uint;
    }
    // geteuid takes no arguments and returns the effective Unix user ID.
    let uid = unsafe { geteuid() };
    PathBuf::from(format!("/tmp/konyac-vocabd-{uid}")).join("vocabd.sock")
}
