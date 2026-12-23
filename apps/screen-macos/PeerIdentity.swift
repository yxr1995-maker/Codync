import CryptoKit
import Foundation
import Security

/// Why Codync Screen hung up on whatever listened on `screen.sock` (`refused` to the host, `screen_peer_refused`).
enum PeerRefusal: String, CaseIterable, Sendable {
    /// The kernel couldn't say who it is, or this build has no team to compare with.
    case unidentified
    /// Not codync-host signed by Codync's team.
    case wrongSignature = "wrong_signature"
}

/// Who is on the other end of `screen.sock`. Whoever answers there could ask us to act with our
/// Screen Recording and Accessibility grants, so we talk only to codync-host signed by our own team
/// (`host/src/screen/peer.rs` checks us the same way). The peer is named by its audit token, so a
/// process that takes over a pid can't pass for the host.
enum PeerIdentity {
    /// Our team (`CodyncTeamID` in Info.plist, the build's `DEVELOPMENT_TEAM`).
    static var team: String? {
        guard let team = Bundle.main.object(forInfoDictionaryKey: "CodyncTeamID") as? String,
              !team.isEmpty, !team.hasPrefix("$(")
        else { return nil }
        return team
    }

    static func hostRequirement(team: String) -> String {
        #"anchor apple generic and certificate leaf[subject.OU] = "\#(team)" and identifier "codync-host""#
    }

    enum ForkCertSetting {
        case absent
        case invalid
        case valid([UInt8])
    }

    /// Build-time-injected leaf certificate SHA-256; missing preserves upstream validation,
    /// while a present malformed/non-string value fails closed.
    static var forkCertSetting: ForkCertSetting {
        let object = Bundle.main.object(forInfoDictionaryKey: "CodyncForkSigningCertSHA256")
        guard let object else { return .absent }
        guard let raw = object as? String, let parsed = parseCertSHA256(raw) else { return .invalid }
        return .valid(parsed)
    }

    /// Exactly 64 hex digits (case-insensitive) -> 32 bytes; nil for missing/wrong-length/non-hex input.
    static func parseCertSHA256(_ raw: String?) -> [UInt8]? {
        guard let raw, raw.utf8.count == 64 else { return nil }
        let hex = Array(raw.utf8)
        var out: [UInt8] = []
        out.reserveCapacity(32)
        for i in stride(from: 0, to: 64, by: 2) {
            guard let hi = hexDigit(hex[i]), let lo = hexDigit(hex[i + 1]) else { return nil }
            out.append(hi * 16 + lo)
        }
        return out
    }

    private static func hexDigit(_ b: UInt8) -> UInt8? {
        switch b {
        case 48...57: return b - 48
        case 65...70: return b - 55
        case 97...102: return b - 87
        default: return nil
        }
    }

    /// Whether the peer of `fd` is codync-host: from our pinned fork certificate when injected,
    /// otherwise from our Apple team (100% original upstream check).
    static func checkHost(_ fd: Int32) -> PeerRefusal? {
        switch forkCertSetting {
        case .absent:
            break
        case .invalid:
            return .wrongSignature
        case let .valid(expected):
            return checkPinnedCert(fd, identifier: "codync-host", certSHA256: expected)
        }
        guard let team else { return .unidentified }
        return check(fd, meets: hostRequirement(team: team))
    }

    /// Strict fork check: valid code signature (`SecCodeCheckValidity` without an anchor requirement,
    /// so a self-signed leaf needs no system root trust), exact identifier, exact leaf DER SHA-256.
    static func checkPinnedCert(_ fd: Int32, identifier: String, certSHA256 expected: [UInt8]) -> PeerRefusal? {
        guard expected.count == 32, let code = guestCode(fd) else { return .unidentified }
        guard SecCodeCheckValidity(code, [], nil) == errSecSuccess else { return .wrongSignature }
        var info: CFDictionary?
        guard SecCodeCopySigningInformation(unsafeBitCast(code, to: SecStaticCode.self), SecCSFlags(rawValue: UInt32(kSecCSSigningInformation)), &info) == errSecSuccess,
              let dict = info as? [CFString: Any],
              dict[kSecCodeInfoIdentifier] as? String == identifier
        else { return .wrongSignature }
        guard let certs = dict[kSecCodeInfoCertificates] as? [SecCertificate], let leaf = certs.first else {
            return .wrongSignature // ad-hoc or unsigned: no signing certificate
        }
        let der = SecCertificateCopyData(leaf) as Data
        return Array(SHA256.hash(data: der)) == expected ? nil : .wrongSignature
    }

    private static func guestCode(_ fd: Int32) -> SecCode? {
        var token = audit_token_t()
        var length = socklen_t(MemoryLayout<audit_token_t>.size)
        guard getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, &token, &length) == 0,
              Int(length) == MemoryLayout<audit_token_t>.size
        else { return nil }
        let data = withUnsafeBytes(of: &token) { Data($0) }
        var code: SecCode?
        let attributes = [kSecGuestAttributeAudit: data] as CFDictionary
        guard SecCodeCopyGuestWithAttributes(nil, attributes, [], &code) == errSecSuccess else { return nil }
        return code
    }

    /// Whether the process on the other end of `fd` meets the code `requirement`: nil when it does.
    static func check(_ fd: Int32, meets requirement: String) -> PeerRefusal? {
        guard let code = guestCode(fd) else { return .unidentified }
        var parsed: SecRequirement?
        guard SecRequirementCreateWithString(requirement as CFString, [], &parsed) == errSecSuccess, let parsed else {
            return .wrongSignature
        }
        return SecCodeCheckValidity(code, [], parsed) == errSecSuccess ? nil : .wrongSignature
    }
}
