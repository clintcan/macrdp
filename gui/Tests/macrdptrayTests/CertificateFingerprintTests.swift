import XCTest
@testable import macrdptray

/// Expected values come from `openssl x509 -noout -fingerprint -sha256` and
/// `-sha1` on the same throwaway certificate, not from this code.
final class CertificateFingerprintTests: XCTestCase {
    private let leaf = """
    -----BEGIN CERTIFICATE-----
    MIIBgjCCASegAwIBAgIUQDsHXsxtvCdH3vNb042ezt38/PEwCgYIKoZIzj0EAwIw
    FjEUMBIGA1UEAwwLbWFjcmRwLXRlc3QwHhcNMjYxMjI5MDc0MjI1WhcNMzYxMjI2
    MDc0MjI1WjAWMRQwEgYDVQQDDAttYWNyZHAtdGVzdDBZMBMGByqGSM49AgEGCCqG
    SM49AwEHA0IABM7dqlR1sT55PtFfvq8fWTn83JOyvp7p9Z/ftl7aIxg6ZZ8zjtSE
    0s+o6x2qwS+K/k90/U+JNC2AXTtweux+tw+jUzBRMB0GA1UdDgQWBBR8PgcUoTRJ
    Q7Gv7LZLassl7UEcHzAfBgNVHSMEGDAWgBR8PgcUoTRJQ7Gv7LZLassl7UEcHzAP
    BgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0kAMEYCIQDKyyh31nfFgAXgjgkm
    7HjNgWVy+UoXlrr9yX+fTOyuHwIhAKLaGPucqzSP0kE2NnF5iPWmFtUdvlE519YC
    8ScAZLBv
    -----END CERTIFICATE-----
    """

    private let other = """
    -----BEGIN CERTIFICATE-----
    MIIBijCCAS+gAwIBAgIUFjfyBnTLICBCqXcSH+gzy13Bqc0wCgYIKoZIzj0EAwIw
    GjEYMBYGA1UEAwwPbWFjcmRwLWNoYWluLWNhMB4XDTI2MTIyOTA3NDMxM1oXDTM2
    MTIyNjA3NDMxM1owGjEYMBYGA1UEAwwPbWFjcmRwLWNoYWluLWNhMFkwEwYHKoZI
    zj0CAQYIKoZIzj0DAQcDQgAEPQONox4Hh0p+YM+XFgGsagf6rdUTn+NhXpa5z/Ay
    78U9UR36jjgwI+5LYDKP70QxCN/40/57cbBRESnJA2rFJ6NTMFEwHQYDVR0OBBYE
    FK55XyHjQJdVIpoX1v1eC50VSGa/MB8GA1UdIwQYMBaAFK55XyHjQJdVIpoX1v1e
    C50VSGa/MA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDSQAwRgIhAOQDGbXw
    cVpSs+HN/+rYb9I0/bIAednWInUpzNfHDEipAiEA805izLqSU7dDcclWCMvAxlDq
    MttdgvGfKHv7tiOk2gc=
    -----END CERTIFICATE-----
    """

    private let leafFingerprints = CertificateFingerprints(
        sha256: "01:5A:4E:44:D5:39:29:25:12:CA:21:58:5F:0C:3A:22:2E:2F:B3:76:24:EB:CC:D6:D6:C4:0E:1A:4C:CB:9E:F6",
        sha1: "CE:48:B8:B5:D7:F7:07:9F:B3:E7:14:57:BB:BA:7A:66:D1:A1:FC:FE"
    )

    func testFingerprintsMatchOpenSSL() throws {
        let der = try XCTUnwrap(firstCertificateDER(leaf))
        XCTAssertEqual(certificateFingerprints(der: der), leafFingerprints)
    }

    func testAChainUsesItsFirstCertificate() throws {
        let der = try XCTUnwrap(firstCertificateDER(leaf + "\n" + other))
        XCTAssertEqual(certificateFingerprints(der: der), leafFingerprints)
        let reversed = try XCTUnwrap(firstCertificateDER(other + "\n" + leaf))
        XCTAssertNotEqual(certificateFingerprints(der: reversed), leafFingerprints)
    }

    func testNotACertificate() {
        XCTAssertNil(firstCertificateDER(""))
        XCTAssertNil(firstCertificateDER("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----"))
        XCTAssertNil(firstCertificateDER("-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----"))
        XCTAssertNil(firstCertificateDER("-----BEGIN CERTIFICATE-----\nAAAA"))
    }

    func testTheServersCertificatePath() {
        let home = URL(fileURLWithPath: "/Users/someone")
        XCTAssertEqual(
            serverCertificateURL([:], home: home).path,
            "/Users/someone/Library/Application Support/macrdp/cert.pem"
        )
        XCTAssertEqual(
            serverCertificateURL(["TLS_CERT": "~/certs/full.pem"], home: home).path,
            "/Users/someone/certs/full.pem"
        )
        XCTAssertEqual(
            serverCertificateURL(["TLS_CERT": "/etc/ssl/mac.pem"], home: home).path,
            "/etc/ssl/mac.pem"
        )
        XCTAssertEqual(
            serverCertificateURL(["TLS_CERT": "  "], home: home).path,
            "/Users/someone/Library/Application Support/macrdp/cert.pem"
        )
    }

    func testReadingAFile() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("macrdp-certfp-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let url = dir.appendingPathComponent("cert.pem")
        XCTAssertNil(certificateFingerprints(at: url), "no file yet")
        try leaf.write(to: url, atomically: true, encoding: .utf8)
        XCTAssertEqual(certificateFingerprints(at: url), leafFingerprints)
    }
}
