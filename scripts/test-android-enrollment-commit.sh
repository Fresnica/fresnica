#!/usr/bin/env bash
set -euo pipefail
platform_jar="${1:?Usage: $0 /path/to/android.jar}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
root="$(cd "$(dirname "$0")/.." && pwd)"
sources="$root/bindings/native/platform/android/src"
javac --release 8 -cp "$platform_jar" -d "$work" \
  "$sources/main/java/com/fresnica/sdk/security/WalletUnlockKeyStore.java" \
  "$sources/test/java/com/fresnica/sdk/security/WalletUnlockKeyStoreCommitTest.java"
java -cp "$work:$platform_jar" com.fresnica.sdk.security.WalletUnlockKeyStoreCommitTest
