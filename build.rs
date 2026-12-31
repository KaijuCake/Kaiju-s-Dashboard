use std::path::PathBuf;
use std::process::Command;

fn main() {
    for path in [
        "dashboard.manifest",
        "assets/dashboard.rc",
        "assets/dashboard.ico",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    embed_manifest::embed_manifest_file("dashboard.manifest")
        .expect("could not embed the dashboard's Windows manifest");
    embed_icon();
}

fn embed_icon() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo output directory"));
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"));
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let valid = if target_env == "msvc" {
        let resource = out.join("dashboard-icon.res");
        let mut arg = std::ffi::OsString::from("/fo");
        arg.push(&resource);
        let success = Command::new("rc.exe")
            .current_dir(&manifest_dir)
            .arg("/nologo")
            .arg(arg)
            .arg("assets/dashboard.rc")
            .status()
            .is_ok_and(|status| status.success());
        success.then_some(resource)
    } else if target_env == "gnu" {
        let prefix = match target_arch.as_str() {
            "x86_64" => "x86_64-w64-mingw32",
            "x86" => "i686-w64-mingw32",
            "aarch64" => "aarch64-w64-mingw32",
            _ => "",
        };
        let resource = out.join("dashboard-icon.o");
        let mut compilers = vec![];
        if !prefix.is_empty() {
            compilers.push(format!("{prefix}-windres"));
        }
        compilers.extend(["windres".to_owned()]);
        let success = compilers.into_iter().any(|compiler| {
            Command::new(compiler)
                .current_dir(&manifest_dir)
                .args(["-i", "assets/dashboard.rc", "-O", "coff", "-o"])
                .arg(&resource)
                .status()
                .is_ok_and(|status| status.success())
        });
        success.then_some(resource)
    } else {
        None
    };
    if let Some(resource) = valid {
        println!(
            "cargo:rustc-link-arg-bin=kaijus-dashboard={}",
            resource.display()
        );
    } else {
        println!(
            "cargo:warning=Windows resource compiler unavailable; the dashboard uses the embedded runtime icon."
        );
    }
}
