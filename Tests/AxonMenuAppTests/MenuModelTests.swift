import AxonClient
@testable import AxonMenuApp
import Foundation
import Testing

private let bundle = "/Applications/Axon.app"

private func report(
    version: String = "0.4.0",
    contract: Int? = ShellContract.version,
    accessibility: Bool = true,
    executable: String = "\(bundle)/Contents/MacOS/Axon"
) -> DaemonReport {
    DaemonReport(
        version: version,
        ready: accessibility,
        processId: 4242,
        endpoint: "/tmp/axon.sock",
        provenance: DaemonProvenance(backend: "rust-axon-mac", processId: 4242, executablePath: executable, version: version),
        shellContract: contract,
        session: SessionHealth(interactive: true, graphical: true),
        permissions: [
            PermissionState(name: "accessibility", granted: accessibility, reason: accessibility ? nil : "accessibility-not-granted"),
            PermissionState(name: "screenRecording", granted: true)
        ],
        capabilities: []
    )
}

private func inputs(_ daemon: DaemonState, executable: String? = nil) -> MenuInputs {
    var inputs = MenuInputs(enclosingBundlePath: bundle, shellVersion: "0.4.0", socketPath: "/tmp/axon.sock")
    inputs.daemon = daemon
    if case let .answered(report, _) = daemon {
        inputs.daemonExecutablePath = executable ?? report.provenance?.executablePath
    }
    return inputs
}

private func titles(_ entries: [MenuEntry]) -> [String] {
    entries.compactMap {
        switch $0 {
        case let .label(title): return title
        case let .action(title, _, _, _): return title
        case .separator: return nil
        }
    }
}

private func action(_ entries: [MenuEntry], _ wanted: MenuAction) -> (title: String, enabled: Bool)? {
    for case let .action(title, action, enabled, _) in entries where action == wanted {
        return (title, enabled)
    }
    return nil
}

@Test func anAbsentDaemonLeavesOnlyUpdatesAndQuit() {
    let entries = MenuModel.entries(inputs(.notRunning(socketPath: "/tmp/axon.sock")))
    #expect(titles(entries) == [
        "Axon",
        "Axon daemon not running (/tmp/axon.sock)",
        "Check for Updates...",
        "Quit Axon Menu"
    ])
    #expect(action(entries, .checkForUpdates)?.enabled == true)
}

@Test func aPresentDaemonDrivesTheMenuAndRecoveryNeedsNoRestart() {
    var state = inputs(.notRunning(socketPath: "/tmp/axon.sock"))
    #expect(action(MenuModel.entries(state), .browserAutomation) == nil)
    state = inputs(.answered(report(), stale: false))
    // Whether consent is needed is unknown until the menu opens, and unknown offers the item.
    #expect(titles(MenuModel.entries(state)) == [
        "Axon",
        "Daemon 0.4.0: ready",
        "Browser Automation...",
        "Check for Updates...",
        "Quit Axon Menu"
    ])
}

@Test func aStaleAnswerSaysSoAndKeepsTheLastState() {
    let entries = MenuModel.entries(inputs(.answered(report(), stale: true)))
    #expect(titles(entries).contains("Daemon 0.4.0: ready (not answering; last known state)"))
}

@Test func aMissingOrDifferentContractIsIncompatible() {
    for contract in [nil, ShellContract.version + 1] as [Int?] {
        let state = inputs(.answered(report(contract: contract), stale: false))
        guard case .incompatible = MenuModel.standing(state) else {
            Issue.record("contract \(String(describing: contract)) must be incompatible")
            continue
        }
        let entries = MenuModel.entries(state)
        #expect(titles(entries).contains { $0.hasPrefix("Incompatible daemon at \(bundle)/Contents/MacOS/Axon") })
        #expect(action(entries, .browserAutomation) == nil)
        #expect(action(entries, .checkForUpdates)?.enabled == true)
    }
    let unreadable = inputs(.unreadable("keyNotFound"))
    #expect(MenuModel.standing(unreadable) == .incompatible(path: "/tmp/axon.sock", reason: "keyNotFound"))
}

@Test func versionSkewIsNamedButNotDisabling() {
    let entries = MenuModel.entries(inputs(.answered(report(version: "0.4.1"), stale: false)))
    #expect(titles(entries).contains("Daemon 0.4.1 differs from this menu (0.4.0)"))
    #expect(action(entries, .browserAutomation)?.enabled == true)
}

@Test func aDaemonFromAnotherBundleIsAnIncumbent() {
    let other = report(executable: "/Users/me/Downloads/Axon.app/Contents/MacOS/Axon")
    let entries = MenuModel.entries(inputs(.answered(other, stale: false)))
    #expect(titles(entries) == [
        "Axon",
        "Axon 0.4.0 at /Users/me/Downloads/Axon.app/Contents/MacOS/Axon (pid 4242) is already serving",
        "Use This Copy",
        "Quit Axon Menu"
    ])
    // A sibling bundle whose path merely starts with this one's is still another bundle.
    let sibling = report(executable: "/Applications/Axon.app2/Contents/MacOS/Axon")
    guard case .incumbent = MenuModel.standing(inputs(.answered(sibling, stale: false))) else {
        Issue.record("a prefix match is not containment")
        return
    }
}

@Test func anUngrantedDaemonOffersPermit() {
    let entries = MenuModel.entries(inputs(.answered(report(accessibility: false), stale: false)))
    #expect(titles(entries).contains("Accessibility not granted"))
    #expect(action(entries, .requestAccessibility) != nil)
    #expect(action(MenuModel.entries(inputs(.answered(report(), stale: false))), .requestAccessibility) == nil)
}

@Test func theConsentItemFollowsTheDaemonsNeed() {
    var state = inputs(.answered(report(), stale: false))
    for (need, present) in [(ConsentNeed.none, false), (.request, true), (.explain, true)] {
        state.consentNeed = need
        #expect((action(MenuModel.entries(state), .browserAutomation) != nil) == present, "\(need)")
    }
}

@Test func anUpdateInProgressReplacesTheCheckItem() {
    var state = inputs(.answered(report(), stale: false))
    state.update = .downloading(version: "0.5.0", progress: 0.42)
    let entries = MenuModel.entries(state)
    #expect(titles(entries).contains("Downloading 0.5.0... 42%"))
    #expect(action(entries, .checkForUpdates) == nil)
}
