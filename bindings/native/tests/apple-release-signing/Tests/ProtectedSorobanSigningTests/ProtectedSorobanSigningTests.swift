import Foundation
import XCTest
import FresnicaSDK

final class ProtectedSorobanSigningTests: XCTestCase {
    func testReleasedNativeSdkSignsLiveBlendTransactionWithPasscode() throws {
        let fixture = try jsonFixture("protected-soroban-signing-v1")
        let signing = try jsonFixture("transaction-signing-v1")
        let signerCases = try XCTUnwrap(signing["cases"] as? [[String: Any]])
        let signer = try XCTUnwrap(signerCases.first)
        let transaction = try XCTUnwrap(fixture["transaction"] as? [String: Any])
        let publicKey = try XCTUnwrap(fixture["source_account"] as? String)
        let passcode = "test-passphrase"
        let unsigned = try XCTUnwrap(
            Data(base64Encoded: try XCTUnwrap(transaction["unsigned_xdr_base64"] as? String))
        )
        let expectedSigned = try XCTUnwrap(
            Data(base64Encoded: try XCTUnwrap(transaction["expected_signed_xdr_base64"] as? String))
        )

        let api: FresnicaSdkApiProtocol = FresnicaSdkApi()
        let protectedSigner = try api.protectSecret(
            secret: try XCTUnwrap(signer["secret"] as? String),
            passcode: passcode,
            expectedSignerPublicKey: publicKey
        )
        let authorization = FresnicaSignerAuthorization(core: api)

        let signed = try authorization.signWithPasscode(
            envelopeJson: protectedSigner.envelopeJson,
            appPasscode: passcode,
            expectedSignerPublicKey: publicKey,
            transactionXdr: unsigned,
            networkPassphrase: try XCTUnwrap(fixture["network_passphrase"] as? String)
        )
        XCTAssertEqual(signed, expectedSigned)

        let wrongNetworkSigned = try authorization.signWithPasscode(
            envelopeJson: protectedSigner.envelopeJson,
            appPasscode: passcode,
            expectedSignerPublicKey: publicKey,
            transactionXdr: unsigned,
            networkPassphrase: try XCTUnwrap(fixture["wrong_network_passphrase"] as? String)
        )
        XCTAssertNotEqual(wrongNetworkSigned, expectedSigned)

        XCTAssertThrowsError(
            try authorization.signWithPasscode(
                envelopeJson: protectedSigner.envelopeJson,
                appPasscode: passcode,
                expectedSignerPublicKey: try XCTUnwrap(fixture["wrong_signer_public_key"] as? String),
                transactionXdr: unsigned,
                networkPassphrase: try XCTUnwrap(fixture["network_passphrase"] as? String)
            )
        )
    }

    func testSignsDetachedAuthorizationThroughNativeBinding() throws {
        let fixture = try jsonFixture("soroban-authorization-signing-v1")
        let cases = try XCTUnwrap(fixture["cases"] as? [[String: Any]])
        let item = try XCTUnwrap(cases.first)
        let publicKey = try XCTUnwrap(item["public_key"] as? String)
        let network = try XCTUnwrap(item["network_passphrase"] as? String)
        let unsigned = try XCTUnwrap(
            Data(base64Encoded: try XCTUnwrap(item["unsigned_entry_xdr_base64"] as? String))
        )
        let expected = try XCTUnwrap(
            Data(base64Encoded: try XCTUnwrap(item["signed_entry_xdr_base64"] as? String))
        )
        let passcode = "test-passphrase"
        let api: FresnicaSdkApiProtocol = FresnicaSdkApi()
        XCTAssertGreaterThanOrEqual(api.version().nativeBindingApiVersion, 4)
        let protectedSigner = try api.protectSecret(
            secret: try XCTUnwrap(item["secret"] as? String),
            passcode: passcode,
            expectedSignerPublicKey: publicKey
        )

        func sign(entry: Data, pass: String, signer: String, net: String) throws -> Data {
            try api.signSorobanAuthorizationXdrWithPasscode(
                envelopeJson: protectedSigner.envelopeJson,
                appPasscode: pass,
                expectedSignerPublicKey: signer,
                authorizationEntryXdr: entry,
                networkPassphrase: net
            )
        }

        let signed = try sign(entry: unsigned, pass: passcode, signer: publicKey, net: network)
        XCTAssertEqual(signed, expected)
        XCTAssertNotEqual(try sign(
            entry: unsigned, pass: passcode, signer: publicKey,
            net: "Public Global Stellar Network ; September 2015"
        ), expected)
        XCTAssertThrowsError(try sign(
            entry: unsigned, pass: "wrong-passphrase", signer: publicKey, net: network
        )) { error in
            guard let native = error as? NativeSdkError, case .InvalidPasscode = native else {
                return XCTFail("expected InvalidPasscode")
            }
        }
        XCTAssertThrowsError(try sign(
            entry: unsigned, pass: passcode,
            signer: "GAXUGZINCMWFE5WPBMF4H75RYIH522TEGLZHGI7QXRDNGLEUFZJ4RWNY",
            net: network
        )) { error in
            guard let native = error as? NativeSdkError, case .IdentityMismatch = native else {
                return XCTFail("expected IdentityMismatch")
            }
        }
        XCTAssertThrowsError(try sign(
            entry: unsigned, pass: passcode, signer: publicKey, net: " "
        )) { error in
            guard let native = error as? NativeSdkError, case .InvalidInput = native else {
                return XCTFail("expected InvalidInput")
            }
        }
        for invalid in [Data([1, 2, 3]), signed] {
            XCTAssertThrowsError(try sign(
                entry: invalid, pass: passcode, signer: publicKey, net: network
            )) { error in
                guard let native = error as? NativeSdkError, case .InvalidAuthorization = native else {
                    return XCTFail("expected InvalidAuthorization")
                }
            }
        }
    }

    private func jsonFixture(_ name: String) throws -> [String: Any] {
        let url = try XCTUnwrap(
            Bundle.module.url(
                forResource: name,
                withExtension: "json",
                subdirectory: "Fixtures"
            )
        )
        let data = try Data(contentsOf: url)
        return try XCTUnwrap(
            JSONSerialization.jsonObject(with: data) as? [String: Any]
        )
    }
}
