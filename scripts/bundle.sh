#!/bin/sh
set -e
cd "$(dirname "$0")/.."
PROFILE=debug
if [ "$1" = "--release" ]; then PROFILE=release; cargo build -p agentdeck-app --release; else cargo build -p agentdeck-app; fi
APP=target/AgentDeck.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$PROFILE/agentdeck" "$APP/Contents/MacOS/agentdeck"
cp assets/AgentDeck.icns "$APP/Contents/Resources/AgentDeck.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>AgentDeck</string>
  <key>CFBundleIdentifier</key><string>dev.agentdeck.app</string>
  <key>CFBundleExecutable</key><string>agentdeck</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleIconFile</key><string>AgentDeck</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSMicrophoneUsageDescription</key><string>AgentDeck uses the microphone so dictation can fill the chat input.</string>
  <key>NSSpeechRecognitionUsageDescription</key><string>AgentDeck uses speech recognition so dictation can fill the chat input.</string>
</dict></plist>
PLIST
echo "$APP"
