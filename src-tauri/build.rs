use std::fs;
use std::path::PathBuf;

fn main() {
    // Workaround for newer Cargo layouts (target/<profile>/build/<pkg>/<hash>/out)
    // where tauri-build expects target/<profile>/build/build to exist and looks
    // for WebView2Loader.dll in the wrong directory for GNU Windows builds.
    let out_dir = std::env::var("OUT_DIR").ok().map(PathBuf::from);
    let mut weird_layout: Option<(PathBuf, PathBuf)> = None;
    if let Some(out) = &out_dir {
        if let Some(target_dir) = out.ancestors().nth(3) {
            if target_dir.file_name().and_then(|n| n.to_str()) == Some("build") {
                let _ = fs::create_dir_all(target_dir.join("build"));
                if let Some(profile_dir) = out.ancestors().nth(4) {
                    weird_layout = Some((target_dir.to_path_buf(), profile_dir.to_path_buf()));
                }
            }
        }
    }

    tauri_build::build();

    if let Some((target_dir, profile_dir)) = weird_layout {
        let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
            Ok("x86_64") => Some("x64"),
            Ok("x86") => Some("x86"),
            Ok("aarch64") => Some("arm64"),
            _ => None,
        };
        if target_env == "gnu" {
            if let (Some(arch), Some(out), Ok(entries)) =
                (arch, &out_dir, fs::read_dir(target_dir.join("build")))
            {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path
                        .file_name()
                        .map(|n| n.to_string_lossy().starts_with("webview2-com-sys"))
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    let loader = path.join("out").join(arch).join("WebView2Loader.dll");
                    if loader.exists() {
                        let _ = fs::copy(&loader, out.join("WebView2Loader.dll"));
                        let _ = fs::copy(&loader, profile_dir.join("WebView2Loader.dll"));
                    }
                }
            }
        }
    }
}
