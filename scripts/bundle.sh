#!/bin/sh
set -e
cd "$(dirname "$0")/.."
PROFILE=debug
if [ "$1" = "--release" ]; then PROFILE=release; cargo build -p agentdeck-app --release; else cargo build -p agentdeck-app; fi
APP=target/AgentDeck.app
# A number of its own for each build: macOS caches app icons, and builds that all look the same
# may keep an outdated one in notifications.
BUILD="$(date +%Y.%m%d.%H%M%S)"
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
  <key>CFBundleVersion</key><string>$BUILD</string>
  <key>CFBundleIconFile</key><string>AgentDeck</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsArbitraryLoadsInWebContent</key><true/><key>NSAllowsLocalNetworking</key><true/></dict>
  <key>CFBundleDevelopmentRegion</key><string>fr</string>
  <key>CFBundleLocalizations</key><array><string>fr</string></array>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSMicrophoneUsageDescription</key><string>AgentDeck utilise le micro pour la dictée et les appels vocaux avec le Master.</string>
  <key>NSSpeechRecognitionUsageDescription</key><string>AgentDeck transcrit ta voix pour la dictée et les appels vocaux avec le Master.</string>
</dict></plist>
PLIST
# macOS picks these by the system language, not by the one chosen in the app.
mkdir -p "$APP/Contents/Resources/fr.lproj" "$APP/Contents/Resources/en.lproj"
cat > "$APP/Contents/Resources/fr.lproj/InfoPlist.strings" <<STRINGS
"NSMicrophoneUsageDescription" = "AgentDeck utilise le micro pour la dictée et les appels vocaux avec le Master.";
"NSSpeechRecognitionUsageDescription" = "AgentDeck transcrit ta voix pour la dictée et les appels vocaux avec le Master.";
STRINGS
cat > "$APP/Contents/Resources/en.lproj/InfoPlist.strings" <<STRINGS
"NSMicrophoneUsageDescription" = "AgentDeck uses the microphone for dictation and voice calls with Master.";
"NSSpeechRecognitionUsageDescription" = "AgentDeck transcribes your voice for dictation and voice calls with Master.";
STRINGS
# A stable signature keeps the microphone permission across rebuilds. AGENTDECK_SIGN_ID picks
# the identity; else the first Apple Development one; else ad hoc (macOS may ask again).
SIGN_ID="${AGENTDECK_SIGN_ID:-$(security find-identity -v -p codesigning | awk '/Apple Development/ {print $2; exit}')}"
codesign --force --sign "${SIGN_ID:--}" --identifier dev.agentdeck.app "$APP"
echo "$APP"
