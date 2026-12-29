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

/// The shell's one process-spawning dependency in shell-v2: the enclosing bundle's CLI and exactly
/// `daemon install`, so a different CLI can stand behind that path without touching the shell.
@Test func theFinisherRunsTheEnclosingBundlesCLIWithDaemonInstall() {
    let configuration = UpdateFinisher.configuration(
        enclosingBundle: URL(fileURLWithPath: "/Applications/Axon.app"),
        socketPath: "/tmp/axon.sock"
    )
    #expect(configuration.label == "dev.axon.updater")
    #expect(configuration.propertyListObject["ProgramArguments"] as? [String] == [
        "/Applications/Axon.app/Contents/Resources/bin/axon", "daemon", "install"
    ])
    #expect(configuration.keepAlive == .never)
    #expect(ShellContract.finisherArguments == ["daemon", "install"])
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
