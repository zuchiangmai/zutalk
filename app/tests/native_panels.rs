#![cfg(target_os = "macos")]

use std::path::Path;
use std::process::Command;
use zutalk_core::app::proto::CaptionScenes;

#[test]
fn the_native_caption_host_accepts_the_current_contract_and_draws_both_outputs() {
    let folder = tempfile::tempdir().expect("temporary test directory");
    let scenes = serde_json::to_string(&CaptionScenes::default()).unwrap();
    for check in ["CanvasChecks", "PanelChecks", "BridgeChecks"] {
        let bin = folder.path().join(check);
        let status = Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "swiftc",
                "-swift-version",
                "5",
                "-warnings-as-errors",
                "-D",
                "ZUTALK_TEST",
                "-parse-as-library",
                "native/Contract.swift",
                "native/Canvas.swift",
                "native/Panels.swift",
                "native/Bridge.swift",
            ])
            .arg(format!("tests/native/{check}.swift"))
            .arg("-o")
            .arg(&bin)
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
            .status()
            .expect("Swift toolchain");
        assert!(status.success(), "build {check}");
        assert!(
            Command::new(&bin).arg(&scenes).status().expect("native check").success(),
            "{check}"
        );
    }
}
