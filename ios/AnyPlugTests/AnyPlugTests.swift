import AnyPlugCore
import XCTest

@testable import AnyPlug

final class AnyPlugTests: XCTestCase {
    private func engine() throws -> Engine {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent(UUID().uuidString)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        return try Engine(directory: directory, name: "Test") {}
    }

    func testSharingStartsAndStops() throws {
        let engine = try engine()
        XCTAssertNotEqual(try engine.start(port: 0), 0)
        engine.setConnected(0, true)
        let status = try XCTUnwrap(engine.status())
        XCTAssertTrue(status.sharing)
        XCTAssertEqual(status.controllers.map(\.controller), [0])
        engine.stop()
        XCTAssertEqual(engine.status()?.sharing, false)
    }

    func testPairingCode() throws {
        let engine = try engine()
        let code = try engine.openPairing(minutes: 1)
        XCTAssertEqual(code.split(separator: "-").map(\.count), [4, 4, 4])
        XCTAssertEqual(engine.status()?.pairing, true)
        engine.closePairing()
        XCTAssertEqual(engine.status()?.pairing, false)
    }

    func testAnUnusableDirectoryIsReported() {
        let url = URL(fileURLWithPath: "/dev/null/keys")
        XCTAssertThrowsError(try Engine(directory: url, name: "Test") {})
    }

    func testAddressesAreClassified() {
        XCTAssertEqual(
            Addresses.classify("192.168.1.5", interface: "en0"),
            .init(text: "192.168.1.5", isTailscale: false))
        XCTAssertEqual(
            Addresses.classify("100.101.1.2", interface: "utun3"),
            .init(text: "100.101.1.2", isTailscale: true))
        XCTAssertNil(Addresses.classify("100.101.1.2", interface: "pdp_ip0"))
        XCTAssertNil(Addresses.classify("10.8.0.2", interface: "utun1"))
    }

    func testTxtRecord() {
        XCTAssertEqual(Bonjour.txtRecord(["a=1", "bc"]), [3, 0x61, 0x3D, 0x31, 2, 0x62, 0x63])
    }
}
