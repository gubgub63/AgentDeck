#[cfg(target_os = "macos")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;

#[cfg(target_os = "macos")]
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

#[cfg(target_os = "macos")]
fn plist_value(plist: &Path, key: &str) -> String {
    let output = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", &format!("Print :{key}"), plist.to_str().unwrap()])
        .output()
        .expect("PlistBuddy");
    assert!(
        output.status.success(),
        "PlistBuddy failed for {key}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[cfg(target_os = "macos")]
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
    // Without it macOS may keep an outdated icon in notifications.
    assert!(!plist_value(&plist, "CFBundleVersion").is_empty(), "each build needs its number");
    assert!(
        !plist_value(&plist, "NSMicrophoneUsageDescription").is_empty(),
        "NSMicrophoneUsageDescription must stay in Info.plist"
    );
    assert!(
        !plist_value(&plist, "NSSpeechRecognitionUsageDescription").is_empty(),
        "NSSpeechRecognitionUsageDescription must stay in Info.plist"
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn bundle_script_declares_icon_and_privacy_keys() {
    let script = include_str!("../../../scripts/bundle.sh");
    assert!(script.contains("AgentDeck.icns") || script.contains("CFBundleIconFile"));
    assert!(script.contains("NSMicrophoneUsageDescription"));
    assert!(script.contains("NSSpeechRecognitionUsageDescription"));
}
