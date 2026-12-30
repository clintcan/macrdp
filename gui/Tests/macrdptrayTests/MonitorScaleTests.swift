import XCTest
@testable import macrdptray

final class MonitorScaleTests: XCTestCase {
    func testProfile() throws {
        XCTAssertEqual(MonitorScale.parse(""), [])
        XCTAssertEqual(MonitorScale.parse("auto"), [])
        let example = try XCTUnwrap(MonitorScale.parse(MonitorScale.example))
        XCTAssertEqual(MonitorScale.encode(example), MonitorScale.example)
        var rows = try XCTUnwrap(MonitorScale.parse("2560x1600:-2560:235@150,3840x2160:0:0@175"))
        rows[1].percent = 200
        XCTAssertEqual(MonitorScale.encode(rows), "2560x1600:-2560:235@150,3840x2160:0:0@200")
    }

    func testRejectsMalformedProfile() {
        for bad in ["1920x1080:0:0@100", "1920x1080:0:0@100,1920x1080:0:0@125",
                    "1920x1080:0:0@201,1920x1080:1920:0@125", ",", "bad@150"] {
            XCTAssertNil(MonitorScale.parse(bad))
        }
    }
}
