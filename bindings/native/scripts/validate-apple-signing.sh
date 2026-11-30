#!/usr/bin/env bash
set -euo pipefail

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)"
PACKAGE="${1:?Apple Native SDK build directory or release zip is required}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [ -f "$PACKAGE" ]; then
  mkdir "$WORK/apple"
  ditto -x -k "$PACKAGE" "$WORK/apple"
  PACKAGE="$WORK/apple"
fi
test -d "$PACKAGE/FresnicaSDK.xcframework"
test -d "$PACKAGE/FresnicaSDKFFI.xcframework"

TEST_ROOT="$WORK/consumer"
SOURCE="$ROOT/bindings/native/tests/apple-release-signing"
mkdir -p "$TEST_ROOT/Vendor"
cp "$SOURCE/Package.swift" "$TEST_ROOT/"
cp -R "$SOURCE/Tests" "$TEST_ROOT/"
ditto "$PACKAGE/FresnicaSDK.xcframework" "$TEST_ROOT/Vendor/FresnicaSDK.xcframework"
ditto "$PACKAGE/FresnicaSDKFFI.xcframework" "$TEST_ROOT/Vendor/FresnicaSDKFFI.xcframework"

FIXTURES="$TEST_ROOT/Tests/ProtectedSorobanSigningTests/Fixtures"
mkdir -p "$FIXTURES"
for vector in protected-soroban-signing-v1 transaction-signing-v1 soroban-authorization-signing-v1; do
  cp "$ROOT/spec/test-vectors/$vector.json" "$FIXTURES/"
done

DEVICE_ID="$(xcrun simctl list devices available -j | python3 -c '
import json,sys
for runtime, devices in json.load(sys.stdin)["devices"].items():
    if "iOS" not in runtime:
        continue
    for device in devices:
        if device.get("isAvailable") and device["name"].startswith("iPhone"):
            print(device["udid"])
            raise SystemExit
raise SystemExit("no available iPhone simulator")
')"
xcrun simctl boot "$DEVICE_ID" 2>/dev/null || true
xcrun simctl bootstatus "$DEVICE_ID" -b
cd "$TEST_ROOT"
xcodebuild -list -json > "$WORK/package-list.json"
SCHEME="$(python3 -c '
import json,sys
data=json.load(open(sys.argv[1]))
container=data.get("workspace") or data.get("project")
schemes=container.get("schemes", [])
if not schemes:
    raise SystemExit("no Swift package scheme")
print(schemes[0])
' "$WORK/package-list.json")"
xcodebuild test -scheme "$SCHEME" \
  -destination "platform=iOS Simulator,id=$DEVICE_ID" \
  CODE_SIGNING_ALLOWED=NO
