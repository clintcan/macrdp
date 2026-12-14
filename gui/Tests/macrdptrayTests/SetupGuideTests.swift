import XCTest
@testable import macrdptray

final class SetupGuideTests: XCTestCase {
    func testStartDoesNotKillAnAgentLaunchedByBootstrap() {
        for (running, reloaded) in [(false, false), (false, true), (true, true)] {
            XCTAssertEqual(FirstLaunch.startArguments(service: "svc", running: running, reloaded: reloaded),
                           ["kickstart", "svc"])
        }
        XCTAssertEqual(FirstLaunch.startArguments(service: "svc", running: true, reloaded: false),
                       ["kickstart", "-k", "svc"])
    }

    func testOnlyANewInstallShowsTheGuideAutomatically() {
        XCTAssertTrue(FirstLaunch.shouldShow(alreadyShown: false, agentInstalled: false))
        XCTAssertFalse(FirstLaunch.shouldShow(alreadyShown: true, agentInstalled: false))
        XCTAssertFalse(FirstLaunch.shouldShow(alreadyShown: false, agentInstalled: true))
        XCTAssertFalse(FirstLaunch.shouldShow(alreadyShown: true, agentInstalled: true))
    }

    func testOnlyMissingPermissionsOnTheCurrentServerCanBeRequested() {
        let app = AppController()
        let model = SetupModel(controller: app)
        XCTAssertFalse(model.canRequest(.check))
        model.pid = 51
        model.snapshot = PermissionSnapshot(pid: 51, screen: true, accessibility: false,
                                            checkedAt: 123, requestID: "", restartNeeded: false)
        XCTAssertTrue(model.canRequest(.check))
        XCTAssertFalse(model.canRequest(.screen))
        XCTAssertTrue(model.canRequest(.accessibility))
        XCTAssertFalse(model.granted)
        model.authBlocked = true
        XCTAssertFalse(model.canRequest(.accessibility))
        model.authBlocked = false
        model.pid = 52
        XCTAssertFalse(model.canRequest(.accessibility))
        model.snapshot = PermissionSnapshot(pid: 52, screen: true, accessibility: true,
                                            checkedAt: 456, requestID: "", restartNeeded: true)
        XCTAssertTrue(model.granted)
        XCTAssertTrue(model.needsRestart)
        XCTAssertFalse(model.canRequest(.accessibility))
        XCTAssertTrue(model.canRequest(.check))
    }

    func testOnlyAnEligibleAgentOffersAutomaticRestart() {
        let app = AppController()
        let model = SetupModel(controller: app)
        model.pid = 51
        model.snapshot = PermissionSnapshot(pid: 51, screen: true, accessibility: true,
                                            checkedAt: 123, requestID: "", restartNeeded: true)
        let manual = model.permissionHint
        XCTAssertNotNil(manual)
        XCTAssertFalse(model.canRequest(.apply))
        model.snapshot?.idleApply = false
        XCTAssertEqual(model.permissionHint, manual)
        XCTAssertFalse(model.canRequest(.apply))
        model.snapshot?.idleApply = true
        XCTAssertNotEqual(model.permissionHint, manual)
        XCTAssertTrue(model.canRequest(.apply))
    }

    func testPendingGrantDoesNotOfferDuplicateRequestAndFailedProbeIsExplained() {
        let app = AppController()
        let model = SetupModel(controller: app)
        model.pid = 55
        model.snapshot = PermissionSnapshot(pid: 55, screen: true, accessibility: false,
                                            checkedAt: 127, requestID: "", restartNeeded: true,
                                            screenRestartNeeded: true, accessibilityRestartNeeded: false)
        XCTAssertTrue(model.needsRestart)
        XCTAssertFalse(model.canRequest(.screen))
        XCTAssertTrue(model.canRequest(.accessibility))
        model.snapshot?.freshCheckFailed = true
        XCTAssertNotNil(model.note)
        XCTAssertTrue(model.canRequest(.check))
        XCTAssertFalse(model.canRequest(.accessibility))
        model.snapshot?.freshCheckFailed = false
        XCTAssertNil(model.note)
    }
}

final class PermissionFlowTests: XCTestCase {
    private func report(_ pid: Int = 51, screen: Bool = true, input: Bool = true,
                        restart: Bool = false, failed: Bool = false) -> PermissionSnapshot {
        PermissionSnapshot(pid: pid, screen: screen, accessibility: input, checkedAt: 1,
                           requestID: "", restartNeeded: restart, freshCheckFailed: failed, idleApply: true)
    }

    func testLaunchAndReopenDestination() {
        XCTAssertEqual(PermissionFlow.destination(firstUse: true, report: nil, suppressed: false), .guide)
        XCTAssertEqual(PermissionFlow.destination(firstUse: false, report: nil, suppressed: false), .connection)
        XCTAssertEqual(PermissionFlow.destination(firstUse: false, report: report(), suppressed: false), .connection)
        for missing in [report(screen: false), report(input: false), report(screen: false, input: false)] {
            XCTAssertEqual(PermissionFlow.destination(firstUse: false, report: missing, suppressed: false), .guide)
            XCTAssertEqual(PermissionFlow.destination(firstUse: false, report: missing, suppressed: true), .connection)
        }
    }

    func testRemindOnceUntilRestoredAndNeverOnInconclusiveProbe() {
        var flow = PermissionFlow()
        XCTAssertFalse(flow.observe(report(screen: false, failed: true), suppressed: false))
        XCTAssertTrue(flow.observe(report(screen: false, input: false), suppressed: false))
        XCTAssertFalse(flow.observe(report(input: false, restart: true), suppressed: false))
        XCTAssertFalse(flow.observe(report(), suppressed: false))
        XCTAssertTrue(flow.observe(report(input: false), suppressed: false))
    }

    func testSuppressedGuideStillAppliesBothGrantsOnceForCurrentAgent() {
        var flow = PermissionFlow()
        let now = Date()
        XCTAssertFalse(flow.observe(report(input: false), suppressed: true))
        XCTAssertFalse(flow.shouldRestart(report(input: false, restart: true), now: now))
        XCTAssertFalse(flow.shouldRestart(report(failed: true), now: now))
        XCTAssertFalse(flow.shouldRestart(report(52), now: now))
        // A live grant or successful capture clears the need to restart.
        XCTAssertFalse(flow.shouldRestart(report(), now: now))
        XCTAssertTrue(flow.shouldRestart(report(restart: true), now: now))
        flow.attemptedRestart(pid: 51, now: now)
        XCTAssertFalse(flow.shouldRestart(report(restart: true), now: now.addingTimeInterval(90)))
        XCTAssertFalse(flow.shouldRestart(report(52, restart: true), now: now))
        XCTAssertFalse(flow.shouldRestart(report(52), now: now.addingTimeInterval(90)))
        XCTAssertTrue(PermissionFlow().shouldRestart(report(restart: true), now: now))
    }

    func testRecoveryAndDeferredApplyDoNotForceRestart() {
        var flow = PermissionFlow()
        let now = Date()
        var snapshot = report(restart: true)
        snapshot.idleApply = nil
        XCTAssertFalse(flow.shouldRestart(snapshot, now: now))
        snapshot.idleApply = true
        snapshot.captureRetryPending = true
        XCTAssertFalse(flow.shouldRestart(snapshot, now: now))
        snapshot.captureRetryPending = false
        flow.attemptedRestart(pid: 51, now: now)
        flow.deferred(pid: 51)
        XCTAssertFalse(flow.shouldRestart(snapshot, now: now))
        XCTAssertTrue(flow.shouldRestart(snapshot, now: now.addingTimeInterval(31)))
    }

    func testAutoRestartDefersForInboundConnectionsIncludingLocalTunnels() {
        let idle = "p72\nf12\nn*:61868\nf14\nn127.0.0.1:50801->127.0.0.1:55100\n"
        XCTAssertFalse(AppController.hasInboundConnection(idle))
        XCTAssertTrue(AppController.hasInboundConnection(idle + "n127.0.0.1:61868->127.0.0.1:50120\n"))
        XCTAssertTrue(AppController.hasInboundConnection(idle + "n[::1]:61868->[::1]:50120\n"))
        XCTAssertTrue(AppController.hasInboundConnection(""))
    }
}
