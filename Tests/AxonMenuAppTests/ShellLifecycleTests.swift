import AxonClient
@testable import AxonMenuApp
import Foundation
import Testing

private func temporaryDirectory(_ name: String) throws -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("axon-menu-\(name)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

/// `<bundle>/Contents/Resources/bin/axon daemon install`, run once: the exact job 0.4.1 writes, so
/// that any menu can hand an update to any later release's CLI.
@Test func theFinisherIsTheJobPublishedMenusWrite() throws {
    let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let fixture = try String(contentsOf: root.appendingPathComponent("schema/fixtures/launchd/updater.plist"), encoding: .utf8)
    let written = try UpdateFinisher.propertyList(
        enclosingBundle: URL(fileURLWithPath: "/Users/axon/.local/lib/axon/0.4.1/Axon.app"),
        socketPath: "/tmp/axon.sock"
    )
    #expect(String(decoding: written, as: UTF8.self)
        == fixture.replacingOccurrences(of: "/Users/axon/Library/", with: "\(NSHomeDirectory())/Library/"))
    #expect(ShellContract.finisherArguments == ["daemon", "install"])
}

/// A launchd that answers each call with the next exit code, and remembers the calls.
private final class ScriptedLaunchctl {
    var calls: [String] = []
    private var exitCodes: [Int32]
    private let output: String

    init(_ exitCodes: [Int32], output: String = "") {
        self.exitCodes = exitCodes
        self.output = output
    }

    func run(_ arguments: [String]) -> (exitCode: Int32, output: String) {
        calls.append(arguments[0])
        return (exitCodes.isEmpty ? 0 : exitCodes.removeFirst(), output)
    }
}

@Test func armingReplacesAnEarlierUpdatesJob() throws {
    let directory = try temporaryDirectory("arm")
    defer { try? FileManager.default.removeItem(at: directory) }
    let plist = directory.appendingPathComponent("updater.plist")
    func arm(_ launchctl: ScriptedLaunchctl) throws {
        try UpdateFinisher.arm(
            enclosingBundle: URL(fileURLWithPath: "/Applications/Axon.app"),
            socketPath: "/tmp/axon.sock",
            plistURL: plist,
            launchctl: launchctl.run
        )
    }

    let loaded = ScriptedLaunchctl([5, 0, 0])
    try arm(loaded)
    #expect(loaded.calls == ["bootstrap", "bootout", "bootstrap"])
    #expect(FileManager.default.fileExists(atPath: plist.path))

    let refused = ScriptedLaunchctl([5, 0, 5, 113])
    #expect(throws: UpdateFinisher.LoadFailed.self) { try arm(refused) }
    #expect(refused.calls == ["bootstrap", "bootout", "bootstrap", "kickstart"])
}

@Test func reapingClearsAFinishedJobAndLeavesARunningOne() throws {
    let directory = try temporaryDirectory("reap")
    defer { try? FileManager.default.removeItem(at: directory) }
    let plist = directory.appendingPathComponent("updater.plist")
    try Data("placeholder".utf8).write(to: plist)

    let running = ScriptedLaunchctl([0], output: "gui/501/dev.axon.updater = {\n\tstate = running\n\tpid = 900\n}\n")
    UpdateFinisher.reap(plistURL: plist, launchctl: running.run)
    #expect(running.calls == ["print"])
    #expect(FileManager.default.fileExists(atPath: plist.path))

    let exited = ScriptedLaunchctl([], output: "gui/501/dev.axon.updater = {\n\tstate = not running\n}\n")
    for _ in 0..<2 {
        UpdateFinisher.reap(plistURL: plist, launchctl: exited.run)
        #expect(!FileManager.default.fileExists(atPath: plist.path))
    }
    #expect(exited.calls == ["print", "bootout", "print", "bootout"])
}

/// The update replaces the enclosing `Axon.app`, and its layout is detected from there, not from
/// the nested shell bundle.
@Test func theUpdateTargetIsTheEnclosingBundleInEitherLayout() throws {
    let root = try temporaryDirectory("layout")
    let versioned = root.appendingPathComponent("0.4.0/Axon.app")
    let shell = versioned.appendingPathComponent(AppBundle.nestedMenuRelativePath)
    try FileManager.default.createDirectory(at: shell, withIntermediateDirectories: true)
    try "0.4.0".write(to: root.appendingPathComponent("0.4.0/\(InstallLayout.markerName)"), atomically: true, encoding: .utf8)

    let enclosing = try #require(AppBundle.enclosingApp(ofNested: shell))
    #expect(enclosing.standardizedFileURL == versioned.standardizedFileURL)
    #expect(InstallLayout.detect(bundleURL: enclosing) == .versioned(root: root.standardizedFileURL, version: "0.4.0"))

    let fixed = URL(fileURLWithPath: "/Applications/Axon.app", isDirectory: true)
    let fixedShell = fixed.appendingPathComponent(AppBundle.nestedMenuRelativePath)
    #expect(AppBundle.enclosingApp(ofNested: fixedShell) == fixed)
    #expect(InstallLayout.detect(bundleURL: fixed) == .fixedLocation(bundleURL: fixed))

    // A bundle that is not nested at Contents/Library/Applications has no enclosing app.
    #expect(AppBundle.enclosingApp(ofNested: URL(fileURLWithPath: "/Applications/Axon Menu.app")) == nil)
}

/// The shell anchors updates to its team and to the outer bundle's identifier, never its own.
@Test func theUpdateRequirementNamesTheOuterBundleNotTheCaller() {
    let requirement = ReleaseInstaller.updateRequirement(team: "JBS95V8M7P")
    #expect(requirement == "anchor apple generic and identifier \"com.bleugreen.axon\" and certificate leaf[subject.OU] = \"JBS95V8M7P\"")
    #expect(!requirement.contains(AppBundle.axonMenuIdentifier))
}
