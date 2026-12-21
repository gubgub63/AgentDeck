#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn plist_value(plist: &Path, key: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", &format!("Print :{key}"), plist.to_str().unwrap()])
            .output()
            .expect("PlistBuddy");
        assert!(
            output.status.success(),
            "PlistBuddy failed for {key}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let xml = std::fs::read_to_string(plist).expect("Info.plist");
        let needle = format!("<key>{key}</key><string>");
        let start = xml.find(&needle).unwrap_or_else(|| panic!("missing {key} in Info.plist")) + needle.len();
        let end = xml[start..].find("</string>").unwrap_or_else(|| panic!("unterminated {key}"));
        xml[start..start + end].to_string()
    }
}

#[test]
fn bundle_script_installs_app_icon_and_keeps_speech_privacy_keys() {
    let root = workspace_root();
    let status = Command::new("sh")
        .arg(root.join("scripts/bundle.sh"))
        .current_dir(&root)
        .status()
        .expect("run scripts/bundle.sh");
    assert!(status.success(), "scripts/bundle.sh failed");

    let icns = root.join("target/AgentDeck.app/Contents/Resources/AgentDeck.icns");
    assert!(
        icns.is_file(),
        "expected bundled icon at {}",
        icns.display()
    );

    let plist = root.join("target/AgentDeck.app/Contents/Info.plist");
    assert_eq!(plist_value(&plist, "CFBundleIconFile"), "AgentDeck");
    assert!(
        !plist_value(&plist, "NSMicrophoneUsageDescription").is_empty(),
        "NSMicrophoneUsageDescription must stay in Info.plist"
    );
    assert!(
        !plist_value(&plist, "NSSpeechRecognitionUsageDescription").is_empty(),
        "NSSpeechRecognitionUsageDescription must stay in Info.plist"
    );
}
