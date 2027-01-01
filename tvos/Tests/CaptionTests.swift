import XCTest
@testable import TVSession

final class PlayLimitTests: XCTestCase {
    func testThePlayerIsPausedInTimeAlsoWhenTheSoundChangesMeanwhile() throws {
        XCTAssertNil(TVPlayLimit(["app"]))
        XCTAssertNil(TVPlayLimit(["--pause-after=0"]))
        XCTAssertNil(TVPlayLimit(["--pause-after=x"]))
        var limit = try XCTUnwrap(TVPlayLimit(["app", "--pause-after=15"]))
        let start = ContinuousClock.now
        func over(_ second: Int, paused: Bool = false, playing: Bool = true) -> Bool {
            limit.isOver(paused: paused, playing: playing, at: start + .seconds(second))
        }
        XCTAssertFalse(over(0, playing: false), "nothing is heard yet")
        XCTAssertFalse(over(10))
        XCTAssertFalse(over(20, playing: false), "another sound loads")
        XCTAssertFalse(over(24))
        XCTAssertTrue(over(25))
        XCTAssertTrue(over(26), "until it is paused")
        XCTAssertFalse(over(27, paused: true, playing: false))
        XCTAssertFalse(over(40), "a new time")
        XCTAssertFalse(over(50, paused: true, playing: false))
        XCTAssertFalse(over(56), "a pause ends the time")
        XCTAssertTrue(over(71))
    }
}

final class CaptionTests: XCTestCase {
    func testTheNoteFollowsTheTrackOfTheViewerAndDoesNotStay() {
        var watch = TVCaptionWatch()
        let start = ContinuousClock.now
        let loading = TVCaptions(tracks: 2, loading: true)
        XCTAssertNil(watch.look(loading, chosen: false, shown: true, at: start).note)
        XCTAssertEqual(watch.look(loading, chosen: true, shown: true, at: start).note, TVCaptionWatch.loading)
        let failed = TVCaptions(tracks: 2, failed: true)
        XCTAssertEqual(watch.look(failed, chosen: true, shown: true, at: start).note, TVCaptionWatch.failed)
        XCTAssertEqual(watch.look(failed, chosen: true, shown: true, at: start + .seconds(7)).note, TVCaptionWatch.failed)
        XCTAssertNil(watch.look(failed, chosen: true, shown: true, at: start + .seconds(9)).note)
        // Off and on again: a second failure is told again.
        XCTAssertNil(watch.look(failed, chosen: false, shown: true, at: start + .seconds(20)).note)
        XCTAssertEqual(watch.look(failed, chosen: true, shown: true, at: start + .seconds(21)).note, TVCaptionWatch.failed)
    }

    func testSlowSubtitlesLeaveThePictureClearAndStillArrive() {
        let start = ContinuousClock.now
        var watch = TVCaptionWatch()
        let pending = TVCaptions(tracks: 1, loading: true)
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, at: start).note, TVCaptionWatch.loading)
        XCTAssertFalse(watch.isSlow)
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, at: start + .seconds(8)).note, TVCaptionWatch.slow)
        XCTAssertTrue(watch.isSlow)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(18)).note)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(120)).note)
        XCTAssertTrue(watch.isSlow, "a phone still says why")
        let arrived = TVCaptions(tracks: 1, late: 1)
        XCTAssertTrue(watch.look(arrived, chosen: true, shown: true, at: start + .seconds(121)).again)
        XCTAssertFalse(watch.isSlow)
        XCTAssertFalse(watch.look(arrived, chosen: true, shown: true, at: start + .seconds(122)).again)
    }

    func testALateFailureIsToldOnceAcrossAutomaticRetries() {
        let start = ContinuousClock.now
        var watch = TVCaptionWatch()
        let pending = TVCaptions(tracks: 1, loading: true)
        let failure = TVCaptions(tracks: 1, failed: true)
        _ = watch.look(pending, chosen: true, shown: true, at: start)
        XCTAssertEqual(watch.look(failure, chosen: true, shown: true, at: start + .seconds(300)).note, TVCaptionWatch.failed)
        XCTAssertNil(watch.look(failure, chosen: true, shown: true, at: start + .seconds(308)).note)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(309)).note)
        XCTAssertNil(watch.look(failure, chosen: true, shown: true, at: start + .seconds(310)).note)
        _ = watch.look(pending, chosen: false, shown: true, at: start + .seconds(311))
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, at: start + .seconds(312)).note, TVCaptionWatch.loading)
    }

    func testTheMenuKeepsTheStatusAfterTheNoteAndANewTrackGetsItsOwnTime() {
        let start = ContinuousClock.now
        var watch = TVCaptionWatch()
        let pending = TVCaptions(tracks: 2, loading: true)
        _ = watch.look(pending, chosen: true, shown: true, track: 0, at: start)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, track: 0, at: start + .seconds(18)).note)
        var rows = TVCaptionRows(names: ["A", "B"], chosen: "A", loading: true)
        XCTAssertEqual(rows.trouble, TVCaptionWatch.loading)
        rows.chosen = nil
        XCTAssertNil(rows.trouble)
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, track: 1, at: start + .seconds(19)).note,
                       TVCaptionWatch.loading)
    }

    func testAskingAgainGivesTheSameTrackAnotherEightSeconds() {
        var watch = TVCaptionWatch()
        let start = ContinuousClock.now
        let pending = TVCaptions(tracks: 1, loading: true)
        _ = watch.look(pending, chosen: true, shown: true, at: start)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(18)).note)
        watch.showLoadingAgain()
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, at: start + .seconds(19)).note, TVCaptionWatch.loading)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(37)).note)
    }

    func testChoosingTheFailedTrackAgainStartsANewAttemptButOpeningControlsDoesNot() {
        var watch = TVCaptionWatch()
        let start = ContinuousClock.now
        let failure = TVCaptions(tracks: 1, failed: true)
        let pending = TVCaptions(tracks: 1, loading: true)
        _ = watch.look(failure, chosen: true, shown: true, at: start)
        watch.showLoadingAgain()
        XCTAssertNil(watch.look(failure, chosen: true, shown: true, at: start + .seconds(12)).note)
        XCTAssertNil(watch.look(pending, chosen: true, shown: true, at: start + .seconds(13)).note)
        watch.retrySelection()
        XCTAssertEqual(watch.look(pending, chosen: true, shown: true, at: start + .seconds(14)).note, TVCaptionWatch.loading)
        XCTAssertEqual(watch.look(failure, chosen: true, shown: true, at: start + .seconds(90)).note, TVCaptionWatch.failed)
        XCTAssertNil(watch.look(failure, chosen: true, shown: true, at: start + .seconds(99)).note)
    }

    func testATextThatWasNeverSeenLoadingIsStillReadAgainOnce() {
        var watch = TVCaptionWatch()
        XCTAssertFalse(watch.look(TVCaptions(tracks: 1), chosen: true, shown: true).again)
        XCTAssertTrue(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: true).again)
        XCTAssertFalse(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: true).again)
    }

    func testATextThatComesBeforeThePictureWaitsForIt() {
        var watch = TVCaptionWatch()
        XCTAssertFalse(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: false).again)
        XCTAssertFalse(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: false).again)
        XCTAssertTrue(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: true).again)
        XCTAssertFalse(watch.look(TVCaptions(tracks: 1, late: 1), chosen: true, shown: true).again)
    }

    func testAVideoWithoutSubtitlesSaysWhy() {
        XCTAssertNil(TVCaptions(tracks: 1, pictures: 3).absence)
        XCTAssertEqual(TVCaptions().absence, "None for this video")
        XCTAssertEqual(TVCaptions(pictures: 2).absence, "Pictures only")
        XCTAssertNil(TVLacks().sentence)
        XCTAssertNil(TVLacks(captions: TVCaptions(tracks: 1, pictures: 3)).sentence)
        XCTAssertEqual(TVLacks(captions: TVCaptions()).sentence, "This video has no subtitles.")
        XCTAssertEqual(TVLacks(captions: TVCaptions(forced: 1)).sentence, "This video has subtitles only for its foreign lines.")
        XCTAssertEqual(TVLacks(captions: TVCaptions(pictures: 2), sounds: true).sentence,
                       "The subtitles of this video are pictures, which this iPhone cannot show. "
                           + "This iPhone plays only the first audio track yet.")
    }

    func testPicturesAreNamedAndNotOfferedYet() throws {
        let reply = #"{"captions":{"tracks":0,"pictures":2,"pictureTracks":[{"index":5,"name":"English"}],"loading":false,"failed":false,"late":0}}"#
        var captions = try XCTUnwrap(JSONDecoder().decode(TVReply.self, from: Data(reply.utf8)).captions)
        XCTAssertEqual(captions.pictureTracks, [TVPictureTrack(index: 5, name: "English")])
        XCTAssertEqual(captions.drawable, [])
        XCTAssertEqual(captions.absence, "Pictures only")
        captions.tracks = 1
        XCTAssertEqual(captions.drawable, [])
        XCTAssertEqual(TVCaptions(pictures: 1).drawable, [])
    }

    func testOffInTheMenuOfTheAppIsKeptUntilATrackIsOn() {
        var memory = TVCaptionMemory()
        XCTAssertNil(memory.keep(nil), "the settings of the device decide")
        XCTAssertEqual(memory.keep("English"), .track("English"))
        XCTAssertNil(memory.keep(nil), "Off in the menu of AVKit is in the settings of the device")
        memory.applied(.off)
        XCTAssertEqual(memory.keep(nil), .off)
        XCTAssertEqual(memory.keep(nil), .off)
        XCTAssertEqual(memory.keep("Russian"), .track("Russian"))
        XCTAssertNil(memory.keep(nil))
        memory.applied(.off)
        memory.applied(.track("English"))
        XCTAssertNil(memory.keep(nil), "a track that is not there any more is not Off")
        XCTAssertTrue(memory.isAskedFor("English"))
        XCTAssertFalse(memory.isAskedFor("English · Forced"), "the system shows that one by itself")
        memory.applied(.track("English · Forced"))
        XCTAssertTrue(memory.isAskedFor("English · Forced"))
        XCTAssertEqual(memory.keep("English · Forced"), .track("English · Forced"))
        XCTAssertEqual(memory.keep("Russian"), .track("Russian"), "chosen in the menu of AVKit")
        XCTAssertFalse(memory.isAskedFor("English · Forced"))
    }

    func testTheMenuOfAPhonePromisesOnlyWhatItCanShow() {
        var rows = TVCaptionRows(names: ["English", "English · SDH"], chosen: nil, failed: true)
        XCTAssertNil(rows.trouble, "nothing is on")
        XCTAssertNil(rows.remark)
        rows.chosen = "English · SDH"
        XCTAssertEqual(rows.trouble, "Did not load. Choose it again to retry.")
        rows.failed = false
        XCTAssertNil(rows.trouble)
        rows.silent = true
        XCTAssertEqual(rows.trouble, "There are no lines in it.")
        rows.silent = false
        rows.pictures = 1
        XCTAssertEqual(rows.remark, "1 more is pictures, which this iPhone cannot show")
        rows.pictures = 3
        XCTAssertEqual(rows.remark, "3 more are pictures, which this iPhone cannot show")
    }

    func testTheReplyOfTheCoreIsRead() throws {
        let reply = #"{"times":{"master":3},"captions":{"tracks":2,"pictures":1,"loading":true,"failed":false,"late":4}}"#
        let read = try JSONDecoder().decode(TVReply.self, from: Data(reply.utf8))
        XCTAssertEqual(read.captions, TVCaptions(tracks: 2, pictures: 1, loading: true, late: 4))
        XCTAssertNil(try JSONDecoder().decode(TVReply.self, from: Data(#"{"captions":null}"#.utf8)).captions)
    }
}
