fn main() {
    #[cfg(windows)]
    if std::env::var("TARGET").unwrap().ends_with("windows-msvc") {
        use std::{env, path::PathBuf, process::Command};

        println!("cargo:rerun-if-changed=assets/app.rc");
        println!("cargo:rerun-if-changed=assets/arc-obsidian.ico");
        let mut compiler = find_msvc_tools::find(&env::var("HOST").unwrap(), "rc.exe")
            .unwrap_or_else(|| Command::new("rc.exe"));
        let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("app.res");
        let status = compiler
            .current_dir("assets")
            .args(["/nologo", "/fo"])
            .arg(&resource)
            .arg("app.rc")
            .status()
            .expect("Windows SDK resource compiler");
        assert!(status.success(), "Could not compile ArcSafe icon");
        println!(
            "cargo:rustc-link-arg-bin=arcsafe-gui={}",
            resource.display()
        );
    }
}
