use std::{env, fs, path::Path};

fn main() {
    // The release job stamps its own build workspace. A Cargo profile, feature or
    // environment override must never promote a local build to the shipping identity.
    println!("cargo:rerun-if-changed=../../build-channel");
    println!("cargo:rerun-if-changed=../../channels.json");
    let selected = include_str!("../../build-channel").trim();
    println!("cargo:rustc-check-cfg=cfg(bruk_dev)");
    if selected == "dev" {
        println!("cargo:rustc-cfg=bruk_dev");
    }
    let channels: serde_json::Value =
        serde_json::from_str(include_str!("../../channels.json")).unwrap();
    let variant = match selected {
        "dev" => "Dev",
        "release" => "Release",
        _ => panic!("unknown Bruk build channel"),
    };
    let marker = format!("BRUK-CHANNEL:{selected}!");
    let mut source = format!(
        "const CURRENT: Channel = Channel::{variant};\n#[used]\nstatic MARKER: [u8; {}] = *b{marker:?};\n",
        marker.len(),
    );
    for (key, constant) in [("dev", "DEV"), ("release", "RELEASE")] {
        let value = &channels[key];
        source.push_str(&format!(
            "const {constant}: Identity = Identity {{ name: {:?}, id: {:?}, icon: {:?}, updates: {} }};\n",
            value["name"].as_str().unwrap(), value["id"].as_str().unwrap(),
            value["icon"].as_str().unwrap(), value["updates"].as_bool().unwrap()
        ));
    }
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("channel.rs"),
        source,
    )
    .unwrap();
}
