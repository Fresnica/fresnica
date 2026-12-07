import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const ADAPTER_DIR = path.resolve(TEST_DIR, '../..');
const REPO_DIR = path.resolve(ADAPTER_DIR, '../..');

const REQUIRED_METHODS = [
  'parseAccount',
  'protectSecret',
  'protectMnemonic',
  'generateMnemonic',
  'deriveMnemonicSigner',
  'reprotect',
  'reveal',
  'prepareEd25519Signing',
  'applyEd25519Signature',
  'canUseSystemAuth',
  'hasSystemAuthDomain',
  'initializeSystemAuth',
  'registerSignerSystemAuth',
  'verifyProtectedSignerPassphrase',
  'hasSignerSystemAuth',
  'removeSignerSystemAuth',
  'removeSystemAuthDomain',
  'signMessageWithSystemAuth',
  'signMessageWithPasscode',
  'signSorobanAuthorizationXdrWithPasscode',
  'signSorobanAuthorizationXdrWithSystemAuth',
  'signWithSystemAuth',
  'signWithPasscode',
];

const FORBIDDEN_FRAMEWORK_METHODS = [
  'deriveUnlockKey',
  'validateUnlockKey',
  'signTransactionXdr',
  'signMessage',
  'prepareMessageSigning',
  'verifyMessageSignature',
  'signSorobanAuthorizationXdr',
  'prepareSorobanAuthorizationSigning',
  'applySorobanEd25519Signature',
];

test('Android adapter targets Native SDK and preserves the reviewed JS surface', async () => {
  const source = await readFile(
    path.join(ADAPTER_DIR, 'android/src/main/kotlin/com/fresnica/sdk/reactnative/FresnicaCoreModule.kt'),
    'utf8',
  );
  assert.match(source, /import com\.fresnica\.sdk\.FresnicaSdkApi/);
  assert.doesNotMatch(source, /MobileCoreApi|com\.fresnica\.core/);
  assert.match(source, /const val NAME = "FresnicaCore"/);
  for (const method of REQUIRED_METHODS) {
    assert.match(source, new RegExp(`fun ${method}\\(`), `missing Android framework method ${method}`);
  }
  for (const method of FORBIDDEN_FRAMEWORK_METHODS) {
    assert.doesNotMatch(source, new RegExp(`fun ${method}\\(`), `forbidden Android framework method ${method}`);
  }
  assert.match(source, /message\.toByteArray\(Charsets\.UTF_8\)/, 'Android must encode the reviewed dapp message as explicit UTF-8');
  assert.match(source, /authorization\.verifyProtectedSignerPassphrase\(/, 'Android passphrase verification must stay behind the native authorization facade');
  assert.match(source, /fun hasSignerSystemAuth\(envelopeJson: String, expectedSignerPublicKey: String/);
  assert.match(source, /fun reprotect\([\s\S]*?\)\.also \{ authorization\.removeSignerSystemAuth\(expectedSignerPublicKey\) \}/);
  assert.match(source, /core\.signSorobanAuthorizationXdrWithPasscode\(\s*envelopeJson,\s*appPasscode,\s*expectedSignerPublicKey,\s*entry,\s*networkPassphrase,/s);
  assert.match(source, /authorization\.beginSystemAuthSorobanAuthorizationSign\(\s*envelopeJson,\s*expectedSignerPublicKey,\s*entry,\s*networkPassphrase,?\s*\)/);
  assert.match(source, /NativeSdkException\.InvalidAuthorization -> promise\.reject\(ERROR_INVALID_AUTHORIZATION/);
  assert.match(source, /authorization\.signWithPasscode\(\s*envelopeJson,\s*appPasscode,\s*expectedSignerPublicKey,\s*transactionXdr,\s*networkPassphrase,/s, 'Android must forward the exact signer, transaction bytes and network to Native SDK');
});


test('Android adapter distinguishes biometric lockout from cancellation and failure', async () => {
  const source = await readFile(
    path.join(ADAPTER_DIR, 'android/src/main/kotlin/com/fresnica/sdk/reactnative/FresnicaCoreModule.kt'),
    'utf8',
  );
  assert.match(source, /BiometricPrompt\.ERROR_LOCKOUT,\s+BiometricPrompt\.ERROR_LOCKOUT_PERMANENT -> ERROR_SYSTEM_AUTH_LOCKED_OUT/);
  assert.match(source, /ERROR_SYSTEM_AUTH_LOCKED_OUT = "system-auth-locked-out"/);
  assert.match(source, /BiometricPrompt\.ERROR_NEGATIVE_BUTTON,\s+BiometricPrompt\.ERROR_USER_CANCELED,\s+BiometricPrompt\.ERROR_CANCELED -> ERROR_USER_CANCEL/);
  assert.match(source, /else -> ERROR_SYSTEM_AUTH_FAILED\s*\}/);
});

test('Android adapter source borrows the consumer build instead of pinning a toolchain', async () => {
  const [build, init] = await Promise.all([
    readFile(path.join(ADAPTER_DIR, 'android/build.gradle'), 'utf8'),
    readFile(path.join(ADAPTER_DIR, 'android/include.init.gradle'), 'utf8'),
  ]);
  assert.match(build, /apply plugin: 'com\.android\.library'/);
  assert.doesNotMatch(build, /com\.android\.library['"]?\s+version|org\.jetbrains\.kotlin\.android['"]?\s+version/);
  assert.doesNotMatch(build, /^repositories\s*\{/m, 'adapter module must use the consumer repository policy');
  assert.match(build, /rootProject\.ext\.has\('compileSdkVersion'\)/);
  assert.match(build, /Fresnica intentionally does not select a Kotlin plugin version/);
  assert.match(init, /settings\.include\(adapterPath\)/);
  assert.match(init, /projectDir = new File\(adapterProjectDir\)/);
});

test('Apple adapter targets Native SDK and preserves the reviewed bridge surface', async () => {
  const [source, shim] = await Promise.all([
    readFile(path.join(ADAPTER_DIR, 'apple/FresnicaCoreModule.swift'), 'utf8'),
    readFile(path.join(ADAPTER_DIR, 'apple/FresnicaCoreModule.m'), 'utf8'),
  ]);
  assert.match(source, /import FresnicaSDK/);
  assert.match(source, /private let core: FresnicaSdkApiProtocol/);
  assert.match(shim, /RCT_EXTERN_METHOD\(hasSignerSystemAuth:\(NSString \*\)envelopeJson\s+expectedSignerPublicKey:/);
  assert.match(source, /let protected = try core\.reprotect\([\s\S]*?try authorization\.removeSignerSystemAuth\(expectedSignerPublicKey: expectedSignerPublicKey\)\s+resolve\(protectedSignerDictionary\(protected\)\)/);
  assert.equal((source.match(/@unknown default:/g) ?? []).length, 2, 'Swift 6 error mapping must tolerate future Native SDK enum cases');
  assert.doesNotMatch(source, /MobileCoreApi|MobileCoreError/);
  assert.doesNotMatch(source, /class FresnicaSignerAuthorization|class FresnicaWalletUnlockKeyStore/);
  assert.match(shim, /RCT_EXTERN_REMAP_MODULE\(FresnicaCore,\s*FresnicaCoreModule,\s*NSObject\)/);
  for (const method of REQUIRED_METHODS) {
    assert.match(source, new RegExp(`@objc\\(${method}(?=[:)])`), `missing Apple framework method ${method}`);
    assert.match(shim, new RegExp(`RCT_EXTERN_METHOD\\(${method}(?=[:)])`), `missing Apple shim method ${method}`);
  }
  for (const method of FORBIDDEN_FRAMEWORK_METHODS) {
    assert.doesNotMatch(source, new RegExp(`@objc\\(${method}(?=[:)])`), `forbidden Apple framework method ${method}`);
    assert.doesNotMatch(shim, new RegExp(`RCT_EXTERN_METHOD\\(${method}(?=[:)])`), `forbidden Apple shim method ${method}`);
  }
  assert.match(source, /Data\(message\.utf8\)/, 'Apple must encode the reviewed dapp message as explicit UTF-8');
  assert.match(source, /authorization\.verifyProtectedSignerPassphrase\(/, 'Apple passphrase verification must stay behind the native authorization facade');
  assert.match(source, /core\.signSorobanAuthorizationXdrWithPasscode\(\s*envelopeJson: envelopeJson,\s*appPasscode: appPasscode,\s*expectedSignerPublicKey: expectedSignerPublicKey,\s*authorizationEntryXdr: entry,\s*networkPassphrase: networkPassphrase/s);
  assert.match(source, /authorization\.signSorobanAuthorizationXdrWithSystemAuth\(\s*envelopeJson: envelopeJson,\s*expectedSignerPublicKey: expectedSignerPublicKey,\s*authorizationEntryXdr: entry,\s*networkPassphrase: networkPassphrase,\s*reason: reason\s*\)/);
  assert.match(source, /\.InvalidAuthorization\(detail\): return \("invalid-authorization", detail\)/);
  assert.match(source, /authorization\.signWithPasscode\(\s*envelopeJson: envelopeJson,\s*appPasscode: appPasscode,\s*expectedSignerPublicKey: expectedSignerPublicKey,\s*transactionXdr: transactionXdr,\s*networkPassphrase: networkPassphrase/s, 'Apple must forward the exact signer, transaction bytes and network to Native SDK');
});


test('iOS signing requires a biometric Keychain domain', async () => {
  const source = await readFile(
    path.join(REPO_DIR, 'bindings/native/platform/apple/FresnicaWalletUnlockKeyStore.swift'),
    'utf8',
  );
  assert.match(source, /#if os\(iOS\)\s+private static let authenticationPolicy: LAPolicy = \.deviceOwnerAuthenticationWithBiometrics\s+private static let keyAccessFlags: SecAccessControlCreateFlags = \[\.biometryCurrentSet\]\s+#else/);
  assert.match(source, /SecAccessControlCreateWithFlags\(\s*nil,\s*kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly,\s*Self\.keyAccessFlags,/);
  assert.match(source, /#if os\(iOS\)\s+context\.localizedFallbackTitle = ""\s+#endif/);
  assert.match(source, /#if os\(iOS\)\s+if let error = authenticationAvailabilityError\(context\) \{ throw error \}\s+#endif\s+let privateKey = try loadPrivateKey/);
  assert.match(source, /guard record\.biometricsOnly == true else \{ return nil \}/);
});

test('iOS adapter preserves explicit biometric lockout and separate Keychain errors', async () => {
  const [store, adapter] = await Promise.all([
    readFile(path.join(REPO_DIR, 'bindings/native/platform/apple/FresnicaWalletUnlockKeyStore.swift'), 'utf8'),
    readFile(path.join(ADAPTER_DIR, 'apple/FresnicaCoreModule.swift'), 'utf8'),
  ]);
  assert.match(store, /\(error as\? LAError\)\?\.code == \.biometryLockout\s*\{\s*return \.biometryLockedOut/);
  assert.match(store, /status == errSecAuthFailed, authenticationAvailabilityError\(LAContext\(\)\) == \.biometryLockedOut\s*\{\s*throw StoreError\.biometryLockedOut/);
  assert.match(adapter, /case \.biometryLockedOut:\s*return \("system-auth-locked-out",/);
  assert.match(adapter, /case errSecUserCanceled:\s*return \("user-cancel",/);
  assert.match(adapter, /case errSecAuthFailed:\s*return \("system-auth-failed",/);
});

test('Apple binary build compiles framework glue without absorbing Native SDK source', async () => {
  const build = await readFile(path.join(ADAPTER_DIR, 'apple/build.sh'), 'utf8');
  assert.match(build, /FresnicaCoreModule\.swift/);
  assert.match(build, /FresnicaCoreModule\.m/);
  assert.match(build, /FresnicaSDK\.xcframework/);
  assert.doesNotMatch(build, /FresnicaSignerAuthorization\.swift|FresnicaWalletUnlockKeyStore\.swift/);
  assert.match(build, /libFresnicaRNAdapter\.a/);
  assert.match(build, /-create-xcframework/);
  assert.match(build, /! -path '\*macos\*'/, 'iOS device lookup must exclude the macOS Native SDK slice');
  assert.match(build, /Headers\/Private/, 'React Native build must include private CocoaPods header roots when present');
  assert.match(build, /React\/RCTBridgeModule\.h/, 'React Native build must discover the actual RCTBridgeModule header');
  assert.match(build, /REACT_BRIDGE_ROOT/, 'React Native build must derive the include root from a CocoaPods bridge header');
  assert.match(build, /React\.xcframework/, 'modern prebuilt React Native must use the CocoaPods-installed React framework');
  assert.match(build, /REACT_DEVICE_FRAMEWORK/, 'Apple device build must select the installed React framework slice');
  assert.match(build, /REACT_SIMULATOR_FRAMEWORK/, 'Apple simulator build must select the installed React framework slice');
  assert.match(build, /-F/, 'prebuilt React framework must be supplied as a framework search path');
  assert.doesNotMatch(build, /node_modules\/react-native|pod-header-shim\.rb|react-source-headers/, 'Apple adapter must not reconstruct CocoaPods header namespaces from React Native source');
});


test('Apple real-consumer validator reuses Native SDK and checks adapter slices', async () => {
  const validate = await readFile(path.join(ADAPTER_DIR, 'apple/validate-consumer.sh'), 'utf8');
  assert.match(validate, /validate-apple-local\.sh/);
  assert.match(validate, /fresnica-adapter\.mjs/);
  assert.match(validate, /adapter-manifest\.mjs/);
  assert.match(validate, /ios\/Pods/);
  assert.doesNotMatch(validate, /Pods\/Headers\/Public/, 'consumer validator must not assume React headers are public');
  assert.match(validate, /x86_64/);
  assert.match(validate, /arm64/);
});
