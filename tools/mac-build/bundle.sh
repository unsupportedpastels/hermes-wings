# shellcheck shell=bash
# Release build, app bundle and ad-hoc signing.
# Sourced by tools/mac-build-wings.sh, which sets every variable used here.

build_release_bundle() {
  TEMPLATE_APP=""
  if [[ -n "$TEMPLATE_DIR" ]]; then
    if [[ -n "$TEMPLATE_APP_NAME" ]]; then
      TEMPLATE_APP="$TEMPLATE_DIR/$TEMPLATE_APP_NAME"
    else
      FOUND_APPS=()
      for cand in "$TEMPLATE_DIR"/*.app; do
        if [[ -d "$cand" ]]; then
          FOUND_APPS+=("$cand")
        fi
      done
      if [[ "${#FOUND_APPS[@]}" -eq 1 ]]; then
        TEMPLATE_APP="${FOUND_APPS[0]}"
      elif [[ "${#FOUND_APPS[@]}" -eq 0 ]]; then
        echo "mac-build-wings: no *.app bundle found in --template-dir $TEMPLATE_DIR (pass --template-app <name>, or omit --template-dir to build without optional Mac device tools)" >&2
        exit 1
      else
        echo "mac-build-wings: multiple *.app bundles found in --template-dir $TEMPLATE_DIR; specify one with --template-app <name>" >&2
        exit 1
      fi
    fi
    if [[ ! -d "$TEMPLATE_APP" ]]; then
      echo "mac-build-wings: template app not found: $TEMPLATE_APP (check --template-dir / --template-app, or omit --template-dir to build without optional Mac device tools)" >&2
      exit 1
    fi
  fi

  HELPER_SRC="$HELPER_BIN"
  BRIDGE_SRC="$DEVICE_BRIDGE"
  CLIENT_TOOLS_SRC="$CLIENT_TOOLS_DIR"
  if [[ -n "$TEMPLATE_APP" ]]; then
    if [[ -z "$HELPER_SRC" ]]; then
      HELPER_SRC="$TEMPLATE_APP/Contents/Helpers/phoenix-node"
    fi
    if [[ -z "$BRIDGE_SRC" ]]; then
      BRIDGE_SRC="$TEMPLATE_APP/Contents/Resources/device-mac.cjs"
    fi
    if [[ -z "$CLIENT_TOOLS_SRC" && -d "$TEMPLATE_APP/Contents/Resources/client-tools" ]]; then
      CLIENT_TOOLS_SRC="$TEMPLATE_APP/Contents/Resources/client-tools"
    fi
  fi

  HAS_HELPER=0
  if [[ -n "$TEMPLATE_APP" ]]; then
    if [[ ! -f "$HELPER_SRC" ]]; then
      echo "mac-build-wings: missing template helper: $HELPER_SRC (pass --helper-bin <path> with a pre-signed macOS Node binary, or omit --template-dir to build without optional Mac device tools)" >&2
      exit 1
    fi
    if [[ ! -f "$BRIDGE_SRC" ]]; then
      echo "mac-build-wings: missing template device bridge: $BRIDGE_SRC (pass --device-bridge <path> with device-mac.cjs matching the SHA-256 pinned in crates/wings-platform/src/services/mac_helper.rs, or omit --template-dir to build without optional Mac device tools)" >&2
      exit 1
    fi
    HAS_HELPER=1
  elif [[ -n "$HELPER_SRC" || -n "$BRIDGE_SRC" ]]; then
    if [[ -z "$HELPER_SRC" ]]; then
      echo "mac-build-wings: --device-bridge requires --helper-bin <path> (both the pre-signed macOS Node binary and device-mac.cjs are required together by crates/wings-platform/src/services/mac_helper.rs)" >&2
      exit 1
    fi
    if [[ -z "$BRIDGE_SRC" ]]; then
      echo "mac-build-wings: --helper-bin requires --device-bridge <path> (both the pre-signed macOS Node binary and device-mac.cjs are required together by crates/wings-platform/src/services/mac_helper.rs)" >&2
      exit 1
    fi
    HAS_HELPER=1
  else
    echo "note: building $APP_BUNDLE_NAME without optional Mac device-bridge helper (pass --template-dir or --helper-bin + --device-bridge to include it; native chat and gateway connections still work)"
  fi

  if [[ -z "$WEBAPP_DIR" ]]; then
    echo "note: --webapp-dir not set; secondary WKWebView surfaces will be unavailable until dist-webapp is bundled or passed at runtime (build apps/desktop from NousResearch/hermes-agent)"
  fi

  echo "==> cargo build --release -p wings-app --bin $EXECUTABLE_NAME ($TARGET_TRIPLE)"
  (cd "$SRC_DIR" && run_isolated_cargo build --release -p wings-app --bin "$EXECUTABLE_NAME")

  BIN_SRC="$TARGET_DIR/$TARGET_TRIPLE/release/$EXECUTABLE_NAME"
  if [[ ! -f "$BIN_SRC" ]]; then
    echo "mac-build-wings: built binary not found: $BIN_SRC" >&2
    exit 1
  fi

  APP_DIR="$OUT_DIR/$APP_BUNDLE_NAME"
  CONTENTS="$APP_DIR/Contents"
  if [[ -n "$TEMPLATE_APP" ]]; then
    echo "==> assembling $APP_DIR (read-only template: $TEMPLATE_APP)"
  else
    echo "==> assembling $APP_DIR (standalone, no template)"
  fi
  if [[ -e "$APP_DIR" || -L "$APP_DIR" ]]; then
    if [[ -d "$APP_DIR" && ! -L "$APP_DIR" ]]; then
      find "$APP_DIR" -type d ! -perm -u+w -exec chmod u+w {} + 2>/dev/null || true
    fi
    rm -rf "$APP_DIR"
  fi
  mkdir -p "$CONTENTS/MacOS" "$CONTENTS/Helpers" "$CONTENTS/Resources"

  cp "$BIN_SRC" "$CONTENTS/MacOS/$EXECUTABLE_NAME"
  chmod 0755 "$CONTENTS/MacOS/$EXECUTABLE_NAME"

  HELPER_SRC_SHA=""
  BRIDGE_SRC_SHA=""
  HELPER_DST=""
  BRIDGE_DST=""
  if [[ "$HAS_HELPER" -eq 1 ]]; then
    # Copy helper binary and device bridge script verbatim without mutating signatures.
    HELPER_SRC_SHA="$(shasum -a 256 "$HELPER_SRC" | awk '{print $1}')"
    BRIDGE_SRC_SHA="$(shasum -a 256 "$BRIDGE_SRC" | awk '{print $1}')"
    HELPER_DST="$CONTENTS/Helpers/phoenix-node"
    BRIDGE_DST="$CONTENTS/Resources/device-mac.cjs"
    cp -p "$HELPER_SRC" "$HELPER_DST"
    cp -p "$BRIDGE_SRC" "$BRIDGE_DST"
  fi

  CLIENT_TOOLS_DST="$CONTENTS/Resources/client-tools"
  CLIENT_TOOLS_MANIFEST_SRC=""
  if [[ -n "$CLIENT_TOOLS_SRC" && -d "$CLIENT_TOOLS_SRC" ]]; then
    CLIENT_TOOLS_MANIFEST_SRC="$SHORT_TMP/client-tools.src.sha256"
    hash_tree_sha256 "$CLIENT_TOOLS_SRC" > "$CLIENT_TOOLS_MANIFEST_SRC"
    copy_tree_cow_or_plain "$CLIENT_TOOLS_SRC" "$CLIENT_TOOLS_DST"
  fi

  if [[ -n "$WEBAPP_DIR" ]]; then
    if [[ ! -d "$WEBAPP_DIR" ]]; then
      echo "mac-build-wings: --webapp-dir not found: $WEBAPP_DIR" >&2
      exit 1
    fi
    echo "==> copying dist-webapp from $WEBAPP_DIR"
    copy_tree_cow_or_plain "$WEBAPP_DIR" "$CONTENTS/Resources/dist-webapp"
  fi

  if [[ -z "$FONTS_DIR" && -d "$SRC_DIR/crates/wings-icons/assets/fonts" ]]; then
    FONTS_DIR="$SRC_DIR/crates/wings-icons/assets/fonts"
  fi
  if [[ -n "$FONTS_DIR" ]]; then
    if [[ ! -d "$FONTS_DIR" ]]; then
      echo "mac-build-wings: --fonts-dir not found: $FONTS_DIR" >&2
      exit 1
    fi
    echo "==> copying Portal fonts from $FONTS_DIR"
    copy_tree_cow_or_plain "$FONTS_DIR" "$CONTENTS/Resources/fonts"
  fi

  if [[ -f "$SRC_DIR/THIRD-PARTY-NOTICES.txt" ]]; then
    cp "$SRC_DIR/THIRD-PARTY-NOTICES.txt" "$CONTENTS/Resources/THIRD-PARTY-NOTICES.txt"
  fi

  if [[ -n "$FIXTURE_PATH" ]]; then
    if [[ ! -f "$FIXTURE_PATH" ]]; then
      echo "mac-build-wings: --fixture not found: $FIXTURE_PATH" >&2
      exit 1
    fi
    echo "==> copying golden fixture from $FIXTURE_PATH"
    cp "$FIXTURE_PATH" "$CONTENTS/Resources/golden-state.json"
  fi

  ICON_PLIST_ENTRY=""
  DEFAULT_ICON_PNG="$SRC_DIR/crates/wings-icons/assets/brand/app-icon-dark-png.png"
  if [[ -n "$ICON_PATH" ]]; then
    if [[ ! -f "$ICON_PATH" ]]; then
      echo "mac-build-wings: --icon not found: $ICON_PATH" >&2
      exit 1
    fi
    cp "$ICON_PATH" "$CONTENTS/Resources/AppIcon.icns"
    ICON_PLIST_ENTRY=$'  <key>CFBundleIconFile</key>\n  <string>AppIcon</string>\n'
  elif [[ -n "$TEMPLATE_APP" && -f "$TEMPLATE_APP/Contents/Resources/AppIcon.icns" ]]; then
    cp -p "$TEMPLATE_APP/Contents/Resources/AppIcon.icns" "$CONTENTS/Resources/AppIcon.icns"
    ICON_PLIST_ENTRY=$'  <key>CFBundleIconFile</key>\n  <string>AppIcon</string>\n'
  elif [[ -f "$DEFAULT_ICON_PNG" ]] \
    && command -v sips >/dev/null 2>&1 \
    && command -v iconutil >/dev/null 2>&1; then
    ICONSET_DIR="$SHORT_TMP/AppIcon.iconset"
    rm -rf "$ICONSET_DIR"
    mkdir -p "$ICONSET_DIR"
    echo "==> generating AppIcon.icns from $DEFAULT_ICON_PNG"
    for spec in \
      "16:icon_16x16.png" \
      "32:icon_16x16@2x.png" \
      "32:icon_32x32.png" \
      "64:icon_32x32@2x.png" \
      "128:icon_128x128.png" \
      "256:icon_128x128@2x.png" \
      "256:icon_256x256.png" \
      "512:icon_256x256@2x.png" \
      "512:icon_512x512.png" \
      "1024:icon_512x512@2x.png"; do
      px="${spec%%:*}"
      fname="${spec#*:}"
      sips -z "$px" "$px" -s format png "$DEFAULT_ICON_PNG" --out "$ICONSET_DIR/$fname" >/dev/null
    done
    iconutil -c icns "$ICONSET_DIR" -o "$CONTENTS/Resources/AppIcon.icns"
    rm -rf "$ICONSET_DIR"
    ICON_PLIST_ENTRY=$'  <key>CFBundleIconFile</key>\n  <string>AppIcon</string>\n'
  fi

  ESC_DISPLAY_NAME="$(xml_escape "$DISPLAY_NAME")"
  ESC_EXECUTABLE_NAME="$(xml_escape "$EXECUTABLE_NAME")"
  ESC_BUNDLE_ID="$(xml_escape "$BUNDLE_ID")"
  ESC_SHORT_VERSION="$(xml_escape "$SHORT_VERSION")"
  ESC_BUNDLE_VERSION="$(xml_escape "$BUNDLE_VERSION")"
  ESC_MIN_MACOS_VERSION="$(xml_escape "$MIN_MACOS_VERSION")"

  cat > "$CONTENTS/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>${ESC_DISPLAY_NAME}</string>
  <key>CFBundleExecutable</key>
  <string>${ESC_EXECUTABLE_NAME}</string>
  <key>CFBundleIdentifier</key>
  <string>${ESC_BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${ESC_DISPLAY_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${ESC_SHORT_VERSION}</string>
  <key>CFBundleURLTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeRole</key>
      <string>Editor</string>
      <key>CFBundleURLName</key>
      <string>${ESC_DISPLAY_NAME} Protocol</string>
      <key>CFBundleURLSchemes</key>
      <array>
        <string>hermes</string>
      </array>
    </dict>
  </array>
  <key>CFBundleVersion</key>
  <string>${ESC_BUNDLE_VERSION}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>${ESC_MIN_MACOS_VERSION}</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Hermes Wings connects to Hermes servers on your local network.</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>Hermes Wings uses the microphone for voice conversations, dictation and listening for the wake word, only when you turn them on.</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
${ICON_PLIST_ENTRY}</dict>
</plist>
EOF

  HELPER_SHA_BEFORE=""
  BRIDGE_SHA_BEFORE=""
  if [[ "$HAS_HELPER" -eq 1 ]]; then
    HELPER_SHA_BEFORE="$(shasum -a 256 "$HELPER_DST" | awk '{print $1}')"
    BRIDGE_SHA_BEFORE="$(shasum -a 256 "$BRIDGE_DST" | awk '{print $1}')"
    if [[ "$HELPER_SHA_BEFORE" != "$HELPER_SRC_SHA" ]]; then
      echo "mac-build-wings: phoenix-node SHA-256 mismatch against template (src=$HELPER_SRC_SHA dst=$HELPER_SHA_BEFORE)" >&2
      exit 1
    fi
    if [[ "$BRIDGE_SHA_BEFORE" != "$BRIDGE_SRC_SHA" ]]; then
      echo "mac-build-wings: device-mac.cjs SHA-256 mismatch against template (src=$BRIDGE_SRC_SHA dst=$BRIDGE_SHA_BEFORE)" >&2
      exit 1
    fi
  fi
  if [[ -n "$CLIENT_TOOLS_MANIFEST_SRC" ]]; then
    CLIENT_TOOLS_MANIFEST_BEFORE="$SHORT_TMP/client-tools.before.sha256"
    hash_tree_sha256 "$CLIENT_TOOLS_DST" > "$CLIENT_TOOLS_MANIFEST_BEFORE"
    if ! cmp -s "$CLIENT_TOOLS_MANIFEST_SRC" "$CLIENT_TOOLS_MANIFEST_BEFORE"; then
      echo "mac-build-wings: client-tools SHA-256 mismatch against template" >&2
      exit 1
    fi
  fi

  echo "==> ad-hoc signing Contents/MacOS/$EXECUTABLE_NAME (non-recursive)"
  codesign --force --sign - "$CONTENTS/MacOS/$EXECUTABLE_NAME"

  echo "==> ad-hoc signing outer bundle $APP_DIR (non-recursive; preserving helper signature)"
  codesign --force --sign - --identifier "$BUNDLE_ID" "$APP_DIR"

  if [[ "$HAS_HELPER" -eq 1 ]]; then
    HELPER_SHA_AFTER="$(shasum -a 256 "$HELPER_DST" | awk '{print $1}')"
    if [[ "$HELPER_SHA_BEFORE" != "$HELPER_SHA_AFTER" ]]; then
      echo "mac-build-wings: phoenix-node SHA-256 changed during signing (before=$HELPER_SHA_BEFORE after=$HELPER_SHA_AFTER)" >&2
      exit 1
    fi
    BRIDGE_SHA_AFTER="$(shasum -a 256 "$BRIDGE_DST" | awk '{print $1}')"
    if [[ "$BRIDGE_SHA_BEFORE" != "$BRIDGE_SHA_AFTER" ]]; then
      echo "mac-build-wings: device-mac.cjs SHA-256 changed during signing (before=$BRIDGE_SHA_BEFORE after=$BRIDGE_SHA_AFTER)" >&2
      exit 1
    fi
  fi
  if [[ -n "$CLIENT_TOOLS_MANIFEST_SRC" ]]; then
    CLIENT_TOOLS_MANIFEST_AFTER="$SHORT_TMP/client-tools.after.sha256"
    hash_tree_sha256 "$CLIENT_TOOLS_DST" > "$CLIENT_TOOLS_MANIFEST_AFTER"
    if ! cmp -s "$CLIENT_TOOLS_MANIFEST_SRC" "$CLIENT_TOOLS_MANIFEST_AFTER"; then
      echo "mac-build-wings: client-tools SHA-256 changed during signing" >&2
      exit 1
    fi
  fi

  if [[ "$HAS_HELPER" -eq 1 ]]; then
    echo "==> verifying signatures (phoenix-node SHA-256 unchanged: $HELPER_SHA_AFTER; device-mac.cjs SHA-256 unchanged: $BRIDGE_SHA_AFTER)"
    codesign --verify --strict --verbose=2 "$HELPER_DST"
  else
    echo "==> verifying bundle signature (no optional helper bundled)"
  fi
  codesign --verify --strict --verbose=2 "$APP_DIR"

  SHA_FILES=("$BIN_SRC" "$CONTENTS/MacOS/$EXECUTABLE_NAME")
  if [[ "$HAS_HELPER" -eq 1 ]]; then
    SHA_FILES+=("$HELPER_DST" "$BRIDGE_DST")
  fi
  shasum -a 256 "${SHA_FILES[@]}" > "$OUT_DIR/SHA256SUMS.mac"
  cat "$OUT_DIR/SHA256SUMS.mac"
  echo "READY $APP_DIR"
}
