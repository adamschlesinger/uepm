use base64::{engine::general_purpose, Engine};
use mockito::Server;
use serde_json::json;
use sha2::{Digest, Sha512};
use std::collections::HashMap;
use tempfile::tempdir;
use uepm::context::UEPMContext;
use uepm::lockfile::{write_lockfile, LockFile, LockedPlugin};

fn make_fake_tarball() -> Vec<u8> {
    use flate2::{write::GzEncoder, Compression};
    use tar::Builder;
    let buf = Vec::new();
    let enc = GzEncoder::new(buf, Compression::default());
    let mut builder = Builder::new(enc);
    let content = b"{\"FileVersion\": 3, \"Version\": 1}";
    let mut header = tar::Header::new_gnu();
    header.set_size(content.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "package/CoolPlugin.uplugin", content.as_ref())
        .unwrap();
    let enc = builder.into_inner().unwrap();
    enc.finish().unwrap()
}

fn sha512_integrity(data: &[u8]) -> String {
    format!("sha512-{}", general_purpose::STANDARD.encode(Sha512::digest(data)))
}

#[tokio::test]
async fn test_install_single_plugin() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Config")).unwrap();
    std::fs::write(dir.path().join("Config/UEPM.ini"), "[Dependencies]\n# empty\n").unwrap();

    let tarball = make_fake_tarball();
    let integrity = sha512_integrity(&tarball);
    let mut server = Server::new_async().await;

    let tarball_url = format!("{}/tarball.tgz", server.url());
    let meta = json!({
        "name": "@acme/cool-plugin",
        "dist-tags": { "latest": "1.0.0" },
        "versions": {
            "1.0.0": {
                "name": "@acme/cool-plugin",
                "version": "1.0.0",
                "dist": { "tarball": tarball_url, "integrity": integrity }
            }
        }
    });

    let _meta_mock = server
        .mock("GET", "/%40acme%2Fcool-plugin")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(meta.to_string())
        .create_async()
        .await;

    let _tarball_mock = server
        .mock("GET", "/tarball.tgz")
        .with_status(200)
        .with_body(tarball)
        .create_async()
        .await;

    let ctx = UEPMContext::for_test(dir.path().to_path_buf(), &server.url(), None);
    uepm::commands::install::run_install(&ctx, &["@acme/cool-plugin".to_string()])
        .await
        .unwrap();

    assert!(ctx.uepm_plugins_dir.join("cool-plugin").join("CoolPlugin.uplugin").exists());

    let manifest = uepm::manifest::read_manifest(&ctx.project_dir).unwrap();
    assert!(manifest.plugins.contains_key("@acme/cool-plugin"));

    let lock = uepm::lockfile::read_lockfile(&ctx.project_dir).unwrap().unwrap();
    assert!(lock.plugins.contains_key("@acme/cool-plugin"));
}

#[tokio::test]
async fn test_install_reresolves_when_locked_version_no_longer_satisfies_range() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Config")).unwrap();
    // Manifest requires ^2.0.0, but the lockfile still pins 1.0.0 (user bumped the range).
    std::fs::write(
        dir.path().join("Config/UEPM.ini"),
        "[Dependencies]\n\"@acme/cool-plugin\" = \"^2.0.0\"\n",
    )
    .unwrap();

    let tarball = make_fake_tarball();
    let integrity = sha512_integrity(&tarball);
    let mut server = Server::new_async().await;

    let tarball_v1_url = format!("{}/tarball-1.tgz", server.url());
    let tarball_v2_url = format!("{}/tarball-2.tgz", server.url());

    let mut lock = LockFile::default();
    lock.plugins.insert(
        "@acme/cool-plugin".to_string(),
        LockedPlugin {
            resolved: "1.0.0".to_string(),
            tarball: tarball_v1_url.clone(),
            sha512: integrity.clone(),
            dependencies: HashMap::new(),
        },
    );
    write_lockfile(dir.path(), &lock).unwrap();

    let meta = json!({
        "name": "@acme/cool-plugin",
        "dist-tags": { "latest": "2.0.0" },
        "versions": {
            "1.0.0": {
                "name": "@acme/cool-plugin",
                "version": "1.0.0",
                "dist": { "tarball": tarball_v1_url, "integrity": integrity }
            },
            "2.0.0": {
                "name": "@acme/cool-plugin",
                "version": "2.0.0",
                "dist": { "tarball": tarball_v2_url, "integrity": integrity }
            }
        }
    });

    let meta_mock = server
        .mock("GET", "/%40acme%2Fcool-plugin")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(meta.to_string())
        .create_async()
        .await;

    let _tarball_v1_mock = server
        .mock("GET", "/tarball-1.tgz")
        .with_status(200)
        .with_body(tarball.clone())
        .create_async()
        .await;

    let tarball_v2_mock = server
        .mock("GET", "/tarball-2.tgz")
        .with_status(200)
        .with_body(tarball)
        .create_async()
        .await;

    let ctx = UEPMContext::for_test(dir.path().to_path_buf(), &server.url(), None);
    uepm::commands::install::run_install(&ctx, &[]).await.unwrap();

    let lock = uepm::lockfile::read_lockfile(&ctx.project_dir).unwrap().unwrap();
    assert_eq!(
        lock.plugins["@acme/cool-plugin"].resolved, "2.0.0",
        "stale lock entry (1.0.0) must be re-resolved against the ^2.0.0 range"
    );
    meta_mock.assert_async().await;
    tarball_v2_mock.assert_async().await;
}

#[tokio::test]
async fn test_install_uses_lock_when_it_satisfies_range() {
    let dir = tempdir().unwrap();
    std::fs::create_dir(dir.path().join("Config")).unwrap();
    std::fs::write(
        dir.path().join("Config/UEPM.ini"),
        "[Dependencies]\n\"@acme/cool-plugin\" = \"^1.0.0\"\n",
    )
    .unwrap();

    let tarball = make_fake_tarball();
    let integrity = sha512_integrity(&tarball);
    let mut server = Server::new_async().await;

    let tarball_url = format!("{}/tarball.tgz", server.url());
    let mut lock = LockFile::default();
    lock.plugins.insert(
        "@acme/cool-plugin".to_string(),
        LockedPlugin {
            resolved: "1.0.0".to_string(),
            tarball: tarball_url,
            sha512: integrity,
            dependencies: HashMap::new(),
        },
    );
    write_lockfile(dir.path(), &lock).unwrap();

    // No metadata mock: a satisfied lock entry must not hit the registry at all.
    let meta_mock = server
        .mock("GET", "/%40acme%2Fcool-plugin")
        .expect(0)
        .create_async()
        .await;

    let _tarball_mock = server
        .mock("GET", "/tarball.tgz")
        .with_status(200)
        .with_body(make_fake_tarball())
        .create_async()
        .await;

    let ctx = UEPMContext::for_test(dir.path().to_path_buf(), &server.url(), None);
    uepm::commands::install::run_install(&ctx, &[]).await.unwrap();

    let lock = uepm::lockfile::read_lockfile(&ctx.project_dir).unwrap().unwrap();
    assert_eq!(lock.plugins["@acme/cool-plugin"].resolved, "1.0.0");
    meta_mock.assert_async().await;
}
