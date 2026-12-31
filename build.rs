fn main() {
    println!("cargo:rerun-if-changed=dashboard.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_manifest::embed_manifest_file("dashboard.manifest")
            .expect("could not embed the dashboard's Windows manifest");
    }
}
