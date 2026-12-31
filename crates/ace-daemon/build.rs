// Build a deterministic, explicitly allowlisted package. Only the host needs
// the bytes. The launcher trusts a digest compiled into its own worker.
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut files = BTreeMap::from([(
        String::from("/ACE.LICENSE"),
        STANDARD.encode(include_bytes!("../../LICENSE")),
    )]);
    println!("cargo:rerun-if-changed=../../launcher");
    for path in include_str!("../../launcher/assets.txt").lines() {
        assert!(
            path.split('/')
                .all(|s| !s.is_empty() && s != "." && s != "..")
        );
        assert!(
            path.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-./_".contains(&c))
        );
        println!("cargo:rerun-if-changed=../../web/{path}");
        let data = fs::read(format!("../../web/{path}")).unwrap();
        assert!(
            files
                .insert(format!("/{path}"), STANDARD.encode(data))
                .is_none()
        );
    }
    let bundle = serde_json::to_vec(&files).unwrap();
    assert!(bundle.len() < 4 * 1024 * 1024);
    let digest = hex::encode(Sha256::digest(&bundle));
    fs::write(out.join("web-ui.json"), &bundle).unwrap();
    let mut shell = Sha256::new();
    for file in [
        "launcher/index.html",
        "launcher/boot.js",
        "launcher/worker.js",
        "web/web-link.js",
        "web/peer.js",
    ] {
        shell.update(Sha256::digest(fs::read(format!("../../{file}")).unwrap()));
    }
    let version = hex::encode(shell.finalize());
    fs::write(
        out.join("worker.js"),
        format!(
            "const SHELL = 'ace-launch-{version}', RELEASE = '{digest}', SIZE = {};\n{}",
            bundle.len(),
            include_str!("../../launcher/worker.js")
        ),
    )
    .unwrap();
}
