use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use factory_bundle::verify_image;

fn program(path: &Path, body: impl AsRef<[u8]>) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn scans_past_the_first_marker_and_rejects_links() {
    let temp = tempfile::tempdir().unwrap();
    let image = temp.path().join("binary");
    let mut bytes = vec![0; 65530];
    bytes.extend_from_slice(b"BRUK-CHANNEL:dev!");
    program(&image, &bytes);
    verify_image("dev", &image).unwrap();
    assert!(verify_image("release", &image).is_err());
    let link = temp.path().join("link");
    symlink(&image, &link).unwrap();
    assert!(verify_image("dev", &link).is_err());
    bytes.extend_from_slice(b"BRUK-CHANNEL:release!");
    program(&image, bytes);
    assert!(verify_image("dev", &image).is_err());
    assert!(verify_image("release", &image).is_err());
    program(&image, "unknown");
    assert!(verify_image("dev", &image).is_err());
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use serde_json::{Value, json};
    use std::process::Command;

    #[test]
    fn checks_both_identities_without_ever_starting_the_app() {
        for channel in ["dev", "release"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            fs::create_dir(root.join("scripts")).unwrap();
            for file in ["channels.json", "scripts/channel.sh"] {
                fs::copy(repo.join(file), root.join(file)).unwrap();
            }
            symlink(repo.join("node_modules"), root.join("node_modules")).unwrap();
            fs::write(root.join("build-channel"), channel).unwrap();
            let channels: Value =
                serde_json::from_slice(&fs::read(root.join("channels.json")).unwrap()).unwrap();
            let mut config = channels[channel].clone();
            config["version"] = json!("1.2.3");
            config["build"] = json!(42);
            config["window"] = json!({"restoreBounds": channel == "release"});
            let bundle = root.join("Renamed Folder.app");
            let contents = bundle.join("Contents");
            let resources = contents.join("Resources");
            let assets = resources.join("nsh/assets");
            fs::create_dir_all(&assets).unwrap();
            fs::create_dir(contents.join("MacOS")).unwrap();
            fs::create_dir(contents.join("Helpers")).unwrap();
            let fixture = contents.join("Helpers/bruk-dev-fixture");
            if channel == "dev" {
                program(&fixture, "#!/bin/sh\ntouch \"$SENTINEL\"");
            }
            let image = contents.join("MacOS/App With Spaces");
            program(
                &image,
                format!("#!/bin/sh\n# BRUK-CHANNEL:{channel}!\ntouch \"$SENTINEL\"\n"),
            );
            let info = json!({
                "CFBundleExecutable": "App With Spaces",
                "CFBundleIdentifier": config["id"],
                "CFBundleName": config["name"],
                "CFBundleDisplayName": config["name"],
                "CFBundleShortVersionString": config["version"],
                "CFBundleVersion": "42",
                "CFBundleIconFile": "AppIcon",
                "CFBundleIconName": config["name"].as_str().unwrap().replace(' ', ""),
            });
            let plist = contents.join("Info.plist");
            fs::write(&plist, info.to_string()).unwrap();
            assert!(
                Command::new("/usr/bin/plutil")
                    .args(["-convert", "binary1"])
                    .arg(&plist)
                    .status()
                    .unwrap()
                    .success()
            );
            let app = resources.join("nsh/app.json");
            fs::write(&app, config.to_string()).unwrap();
            fs::write(resources.join("AppIcon.icns"), "fallback").unwrap();
            fs::write(resources.join("Assets.car"), "native").unwrap();
            let updater = assets.join("nsh-updater.json");
            if channel == "release" {
                config["updater"] = json!({"github":"frithuz/Bruk","publicKey":"key"});
                let mut shipped = config["updater"].clone();
                for key in ["id", "name", "version", "build"] {
                    shipped[key] = config[key].clone();
                }
                fs::write(&updater, shipped.to_string()).unwrap();
            }
            fs::write(root.join("nsh.json"), config.to_string()).unwrap();
            program(
                &root.join("codesign"),
                "#!/bin/sh\ncase $1 in
--verify) test \"$2 $3\" = '--deep --strict' ;;
--display) case $3 in
    */Helpers/bruk-dev-fixture) echo \"Identifier=$SIGNED_ID.fixture\" >&2 ;;
    *) echo \"Identifier=$SIGNED_ID\" >&2 ;;
  esac ;;
*) exit 2 ;;
esac\n",
            );
            let sentinel = root.join("started");
            let check = |id: &str, valid: bool| {
                let result = Command::new(env!("CARGO_BIN_EXE_factory-bundle"))
                    .current_dir(root)
                    .args(["verify", channel])
                    .arg(&bundle)
                    .env("SENTINEL", &sentinel)
                    .env("SIGNED_ID", id)
                    .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
                    .output()
                    .unwrap();
                assert!(!sentinel.exists(), "verification started the application");
                assert_eq!(result.status.success(), valid, "{result:?}");
                if valid {
                    assert_eq!(
                        String::from_utf8(result.stdout).unwrap().trim_end(),
                        image.to_str().unwrap()
                    );
                }
            };
            let id = config["id"].as_str().unwrap();
            check(id, true);
            if channel == "release" {
                program(&fixture, "#!/bin/sh\ntouch \"$SENTINEL\"");
                check(id, false);
                fs::remove_file(&fixture).unwrap();
            } else {
                fs::remove_file(&fixture).unwrap();
                check(id, false);
                symlink(&image, &fixture).unwrap();
                check(id, false);
                fs::remove_file(&fixture).unwrap();
                program(&fixture, "#!/bin/sh\ntouch \"$SENTINEL\"");
            }
            let other = if channel == "dev" { "release" } else { "dev" };
            check(channels[other]["id"].as_str().unwrap(), false);
            for (path, bad) in [
                (&image, format!("BRUK-CHANNEL:{other}!")),
                (&image, "BRUK-CHANNEL:dev!BRUK-CHANNEL:release!".into()),
                (&image, "unknown".into()),
                (&app, json!({"id":channels[other]["id"]}).to_string()),
                (
                    &plist,
                    json!({"CFBundleExecutable":"../../wrong"}).to_string(),
                ),
                (&plist, {
                    let mut stale = info.clone();
                    stale["CFBundleVersion"] = json!("41");
                    stale.to_string()
                }),
            ] {
                let original = fs::read(path).unwrap();
                fs::write(path, bad).unwrap();
                check(id, false);
                fs::write(path, original).unwrap();
            }
            check(id, true);
            for path in [
                &plist,
                &app,
                &resources.join("Assets.car"),
                &contents.join("Helpers"),
                &contents.join("MacOS"),
                &image,
            ] {
                let saved = root.join("saved");
                fs::rename(path, &saved).unwrap();
                symlink(&saved, path).unwrap();
                check(id, false);
                fs::remove_file(path).unwrap();
                fs::rename(saved, path).unwrap();
            }
            if channel == "release" {
                let correct: Value = serde_json::from_slice(&fs::read(&updater).unwrap()).unwrap();
                for (key, value) in [
                    ("build", json!(41)),
                    ("url", json!("https://other.invalid/feed")),
                    ("source", json!("runtime")),
                ] {
                    let mut wrong = correct.clone();
                    wrong[key] = value;
                    fs::write(&updater, wrong.to_string()).unwrap();
                    check(id, false);
                }
            }
            fs::write(updater, "{}").unwrap();
            check(id, false);
        }
    }
}
