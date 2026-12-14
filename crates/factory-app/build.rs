fn main() {
    println!("cargo:rustc-check-cfg=cfg(bruk_dev)");
    println!("cargo:rerun-if-changed=../../build-channel");
    if include_str!("../../build-channel").trim() == "dev" {
        println!("cargo:rustc-cfg=bruk_dev");
    }
}
