import AppKit
import XCTest
@testable import OKPlayerShell

final class QuitReasonTests: XCTestCase {
    private func quitEvent(_ reason: Int? = nil, id: AEEventID = kAEQuitApplication) -> NSAppleEventDescriptor {
        let event = NSAppleEventDescriptor(eventClass: AEEventClass(kCoreEventClass), eventID: id,
                                           targetDescriptor: nil, returnID: AEReturnID(kAutoGenerateReturnID),
                                           transactionID: AETransactionID(kAnyTransactionID))
        if let reason {
            event.setAttribute(NSAppleEventDescriptor(typeCode: OSType(reason)), forKeyword: AEKeyword(kAEQuitReason))
        }
        return event
    }

    func testOnlyTheMacGivesAReason() {
        for reason in [kAELogOut, kAEReallyLogOut, kAERestart, kAEShutDown, kAEShowRestartDialog, kAEShowShutdownDialog] {
            var quit = QuitReason()
            quit.asked(by: quitEvent(Int(reason)), waits: false)
            XCTAssertFalse(quit.isOrdinary(), "\(reason)")
        }
        // ⌘Q has no event at all, the Dock sends one without a reason.
        for event in [nil, quitEvent(), quitEvent(Int(kAEQuitAll)), quitEvent(Int(kAEShutDown), id: kAEOpenApplication)] {
            var quit = QuitReason()
            quit.asked(by: event, waits: false)
            XCTAssertTrue(quit.isOrdinary(), "\(String(describing: event))")
        }
    }

    func testAQuitAfterACancelledLogOutIsOrdinaryAgain() {
        var quit = QuitReason()
        quit.asked(by: quitEvent(Int(kAEReallyLogOut)), waits: false)
        quit.asked(by: nil, waits: false)
        XCTAssertTrue(quit.isOrdinary())
    }

    func testALogOutCountsAlsoWhileTheAppFinishesAnotherQuit() {
        var quit = QuitReason()
        quit.asked(by: nil, waits: false)
        quit.asked(by: quitEvent(Int(kAERestart)), waits: true)
        XCTAssertFalse(quit.isOrdinary())
        quit.asked(by: nil, waits: true)
        XCTAssertFalse(quit.isOrdinary())
    }

    func testAnAnnouncedPowerOffStopsTheInstallUntilItIsTakenForCancelled() {
        var quit = QuitReason()
        let now = Date()
        quit.powerOffAnnounced(at: now)
        quit.asked(by: nil, waits: false)
        XCTAssertFalse(quit.isOrdinary(at: now.addingTimeInterval(1)))
        XCTAssertTrue(quit.isOrdinary(at: now.addingTimeInterval(QuitReason.patience + 1)))
    }
}
