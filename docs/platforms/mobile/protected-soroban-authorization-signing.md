# Protected Soroban Authorization Entry Signing

Maturity: **Normative**

Contract ID: `fresnica-protected-soroban-authorization-signing-v1`

Introduced by `native-sdk-v0.4.0`: Native Binding API 4, canonical React Native adapter 0.4.0. Universal SDK API 5 and Core Client API 5 are unchanged.

## Scope and entry point

This is a separate signing domain from transaction-envelope signing and SEP-53 message signing. It uses the existing Core Ed25519 Soroban authorization signer, not a generic hash signer.

The Mobile adapter exposes one passcode-only method:

```text
signSorobanAuthorizationXdrWithPasscode(
  envelopeJson,
  appPasscode,
  expectedSignerPublicKey,
  authorizationEntryXdrBase64,
  networkPassphrase
) -> signedAuthorizationEntryXdrBase64
```

The native Kotlin/Swift method has the same name and accepts/returns entry XDR bytes instead of base64. Native SDK owns protection, signing and signature insertion. No unlock key, secret, bare signature or generic signing primitive is returned. There is no system-auth version of this Mobile method.

The supported entry is a complete `SorobanAuthorizationEntry` with a direct Classic G-account `Address` or `AddressV2` credential and a standard signature payload (void or signature vector). Source-account credentials are satisfied by transaction signing. C-address credentials, delegated credentials and custom signature payloads need their own provider contract and are not supported here.

## Binding and review

Mobile must review the exact entry, selected network, credential account, signer, full authorized invocation tree (including contract/function/arguments and sub-invocations), nonce and signature expiration ledger before requesting a fresh App Passphrase for that entry. Reject requests that cannot be reviewed or whose authorization is expired. Any change requires a new review. Do not replace the nonce, expiry, address or invocation after approval.

Core verifies that the decrypted protected signer matches `expectedSignerPublicKey`. The credential G-account and signer key may differ only when Ledger Authorization proves that signer is authorized for the credential account on the selected network. The SDK has no ledger or session state and does not prove account authority or threshold completion. Mobile must resolve this authority before signing, not rely on a dapp's claimed account.

The network passphrase must be explicit, non-blank and passed without substitution. Core uses the Stellar preimage for the credential variant: legacy `Address` binds network, nonce, expiration ledger and invocation; `AddressV2` also cryptographically binds the credential address. Mobile must preserve and verify the selected credential address for both variants. A different network produces a different signature; the SDK cannot infer the intended network from XDR.

Signing appends the signer's standard Ed25519 signature value and preserves the credential kind, account, nonce, expiration, invocation tree and existing signature values. Duplicate signatures and unsupported signature payloads are rejected. One signature is not proof of complete authorization.

A detached authorization approval is not permission to sign a later transaction. A Mobile flow that signs a final transaction must independently review it under [Protected Software Transaction Signing](protected-software-signing.md).

## Mobile request ownership

The requesting dapp origin, page/session and request identity are Mobile-owned. Bind them to the selected account, network and exact reviewed entry; cancel on invalidated origin/session or changed request. Return the signed entry only to the original authorized request context. Do not broadcast a transaction or disclose the signed entry to another page as a side effect of this operation.

Require a fresh App Passphrase for each independently approved entry. Never persist the passphrase, unlock key or raw signing material in application state or logs. Mobile must not reconstruct the signing preimage, generate its own signature, or insert signatures itself.

## Errors and verification

Use stable codes: `invalid-input` (including malformed/empty base64 at the bridge or blank network), `invalid-passcode`, `invalid-protected-data`, `identity-mismatch`, `invalid-authorization` (malformed entry XDR, unsupported credentials/signature payload or duplicate signature), and `core-error`. Do not fall back to another signer, network or generic signing method.

The shared signing-only fixture is [soroban-authorization-signing-v1.json](../../../spec/test-vectors/soroban-authorization-signing-v1.json). Core and Native tests verify exact signed XDR and network/identity binding. Android and iOS runtime tests must pass against the packaged SDK before release; the adapter compatibility manifest records this contract ID. The fixture uses a public test key and must not be used for submission or production credentials.
