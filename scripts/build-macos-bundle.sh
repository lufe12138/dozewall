#!/usr/bin/env bash
# DozeWall macOS Apple Silicon (arm64) 标准应用包 (.app) 与安装镜像 (.dmg / .zip) 构建脚本
# 仅使用 macOS 自带系统工具（sips / iconutil / codesign / ditto / hdiutil），零外部依赖。

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_VERSION="${1:-$(grep -E '^version\s*=' "$REPO_ROOT/Cargo.toml" | head -1 | sed -E 's/.*"([^"]+)".*/\1/')}"
BIN_DIR="${2:-$REPO_ROOT/target/release}"
OUT_DIR="${3:-$REPO_ROOT/dist/macos}"

UI_BIN="$BIN_DIR/dozewall-ui"
DAEMON_BIN="$BIN_DIR/dozewalld"
LOGO_PNG="$REPO_ROOT/apps/dozewall-ui/assets/logo_1a.png"

if [[ ! -x "$UI_BIN" || ! -x "$DAEMON_BIN" ]]; then
  echo "ERROR: Missing compiled release binaries in $BIN_DIR (expected dozewall-ui & dozewalld)" >&2
  exit 1
fi

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"

APP_BUNDLE="$OUT_DIR/DozeWall.app"
CONTENTS="$APP_BUNDLE/Contents"
MACOS_DIR="$CONTENTS/MacOS"
RES_DIR="$CONTENTS/Resources"
mkdir -p "$MACOS_DIR" "$RES_DIR"

# 1. 生成高分屏多尺寸 DozeWall.icns 应用图标
ICONSET_DIR="$OUT_DIR/DozeWall.iconset"
mkdir -p "$ICONSET_DIR"
for sz in 16 32 128 256 512; do
  sips -z "$sz" "$sz" "$LOGO_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}.png" >/dev/null
  sz2=$((sz * 2))
  sips -z "$sz2" "$sz2" "$LOGO_PNG" --out "$ICONSET_DIR/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET_DIR" -o "$RES_DIR/DozeWall.icns"
rm -rf "$ICONSET_DIR"

# 2. 组装标准 DozeWall.app 应用包
cp "$UI_BIN" "$MACOS_DIR/dozewall-ui"
cp "$DAEMON_BIN" "$MACOS_DIR/dozewalld"
chmod +x "$MACOS_DIR/dozewall-ui" "$MACOS_DIR/dozewalld"
cp "$REPO_ROOT/LICENSE" "$RES_DIR/LICENSE"
cp "$REPO_ROOT/README.md" "$RES_DIR/README.md"

cat > "$CONTENTS/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>DozeWall</string>
  <key>CFBundleExecutable</key>
  <string>dozewall-ui</string>
  <key>CFBundleIconFile</key>
  <string>DozeWall</string>
  <key>CFBundleIdentifier</key>
  <string>io.dozewall.app</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>DozeWall</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
EOF

# 3. 执行本地临时签名（Ad-hoc signing，确保 Apple Silicon 原生直接运行无损坏报错）
codesign --force --deep --sign - "$APP_BUNDLE"

# 4. 生成保留应用包元数据的 .zip 归档
ZIP_PATH="$OUT_DIR/DozeWall-macos-arm64.zip"
ditto -c -k --sequesterRsrc --keepParent "$APP_BUNDLE" "$ZIP_PATH"

# 5. 生成带 Applications 拖拽快捷入口的压缩 .dmg 安装镜像
DMG_STAGE="$OUT_DIR/dmg-stage"
DMG_PATH="$OUT_DIR/DozeWall-macos-arm64.dmg"
mkdir -p "$DMG_STAGE"
cp -R "$APP_BUNDLE" "$DMG_STAGE/DozeWall.app"
ln -s /Applications "$DMG_STAGE/Applications"
hdiutil create \
  -volname "DozeWall ${APP_VERSION}" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$DMG_PATH" >/dev/null
rm -rf "$DMG_STAGE"

echo "Built macOS Apple Silicon bundle artifacts in $OUT_DIR:"
ls -lh "$DMG_PATH" "$ZIP_PATH"
