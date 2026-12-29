import CryptoKit
import Foundation

/// The fingerprints of the server's TLS certificate, as RDP clients show them
/// when they first connect: SHA-256 (FreeRDP, Windows App) and SHA-1 (mstsc's
/// certificate dialog calls it "Thumbprint").
struct CertificateFingerprints: Equatable {
    let sha256: String
    let sha1: String
}

/// The certificate the server uses: `TLS_CERT` from config.env when set (a
/// leading `~` is the home folder), else the self-signed `cert.pem` macrdp
/// creates in its Application Support folder on first start.
func serverCertificateURL(_ config: [String: String], home: URL) -> URL {
    if let path = config["TLS_CERT"]?.trimmingCharacters(in: .whitespaces), !path.isEmpty {
        if path == "~" { return home }
        if path.hasPrefix("~/") {
            return home.appendingPathComponent(String(path.dropFirst(2)))
        }
        return URL(fileURLWithPath: path)
    }
    return home.appendingPathComponent("Library/Application Support/macrdp/cert.pem")
}

/// The DER bytes of the first certificate in a PEM file: the server's own
/// certificate, which comes first in a full chain too.
func firstCertificateDER(_ pem: String) -> Data? {
    let begin = "-----BEGIN CERTIFICATE-----"
    let end = "-----END CERTIFICATE-----"
    guard let start = pem.range(of: begin),
          let stop = pem.range(of: end, range: start.upperBound..<pem.endIndex)
    else { return nil }
    let body = pem[start.upperBound..<stop.lowerBound].filter { !$0.isWhitespace }
    guard let der = Data(base64Encoded: String(body)), !der.isEmpty else { return nil }
    return der
}

/// Upper-case hex pairs joined by colons, as clients print them.
private func colonHex<D: Sequence>(_ digest: D) -> String where D.Element == UInt8 {
    digest.map { String(format: "%02X", $0) }.joined(separator: ":")
}

func certificateFingerprints(der: Data) -> CertificateFingerprints {
    CertificateFingerprints(
        sha256: colonHex(SHA256.hash(data: der)),
        sha1: colonHex(Insecure.SHA1.hash(data: der))
    )
}

/// The fingerprints of the certificate at `url`, or `nil` when it doesn't
/// exist yet or can't be read.
func certificateFingerprints(at url: URL) -> CertificateFingerprints? {
    guard let pem = try? String(contentsOf: url, encoding: .utf8),
          let der = firstCertificateDER(pem)
    else { return nil }
    return certificateFingerprints(der: der)
}
