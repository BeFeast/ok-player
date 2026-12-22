import IOKit.ps
import XCTest
@testable import OKPlayerShell

final class PowerWatchTests: XCTestCase {
    func testPreparesTheLibraryOnlyWhenPluggedInCoolAndNotSaving() {
        XCTAssertTrue(PowerWatch.allows(source: kIOPMACPowerKey, saving: false, heat: .nominal))
        XCTAssertTrue(PowerWatch.allows(source: kIOPMACPowerKey, saving: false, heat: .fair))
        XCTAssertFalse(PowerWatch.allows(source: kIOPMBatteryPowerKey, saving: false, heat: .nominal))
        XCTAssertFalse(PowerWatch.allows(source: kIOPMUPSPowerKey, saving: false, heat: .nominal))
        XCTAssertFalse(PowerWatch.allows(source: nil, saving: false, heat: .nominal))
        XCTAssertFalse(PowerWatch.allows(source: kIOPMACPowerKey, saving: true, heat: .nominal))
        XCTAssertFalse(PowerWatch.allows(source: kIOPMACPowerKey, saving: false, heat: .serious))
    }
}
