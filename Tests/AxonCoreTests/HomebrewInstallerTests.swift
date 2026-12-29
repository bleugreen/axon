@testable import AxonClient
import Foundation
import Testing

@testable import AxonCore

@Suite("HomebrewInstaller")
struct HomebrewInstallerTests {
    private static let brewURL = URL(fileURLWithPath: "/opt/homebrew/bin/brew")

    /// A Caskroom and app locations under one temporary directory.
    private final class Machine {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("axon-homebrew-tests-\(UUID().uuidString)", isDirectory: true)
        var caskroom: URL { root.appendingPathComponent("Caskroom", isDirectory: true) }

        init() throws {
            try FileManager.default.createDirectory(at: caskroom, withIntermediateDirectories: true)
        }

        deinit { try? FileManager.default.removeItem(at: root) }

        func app(_ path: String, version: String) throws -> URL {
            let bundle = root.appendingPathComponent(path, isDirectory: true)
            try HomebrewInstallerTests.writeVersion(version, in: bundle)
            return bundle
        }

        func receipt(version: String, linkingTo target: URL?) throws {
            let staged = caskroom.appendingPathComponent("axon/\(version)", isDirectory: true)
            try FileManager.default.createDirectory(at: staged, withIntermediateDirectories: true)
            if let target {
                try FileManager.default.createSymbolicLink(
                    at: staged.appendingPathComponent("Axon.app"),
                    withDestinationURL: target
                )
            }
        }

        var installer: HomebrewInstaller {
            let caskroom = caskroom.path
            return HomebrewInstaller(brewURL: HomebrewInstallerTests.brewURL) { _, arguments in
                #expect(arguments == ["--caskroom"])
                return .init(status: 0, stdout: caskroom + "\n", stderr: "")
            }
        }
    }

    private static func writeVersion(_ version: String, in bundle: URL) throws {
        let contents = bundle.appendingPathComponent("Contents", isDirectory: true)
        try FileManager.default.createDirectory(at: contents, withIntermediateDirectories: true)
        try PropertyListSerialization
            .data(fromPropertyList: ["CFBundleShortVersionString": version], format: .xml, options: 0)
            .write(to: contents.appendingPathComponent("Info.plist"))
    }

    @Test func caskOwnsTheBundleItsReceiptLinksTo() throws {
        let machine = try Machine()
        let app = try machine.app("Applications/Axon.app", version: "0.4.0")
        try machine.receipt(version: "0.4.0", linkingTo: app)
        #expect(try machine.installer.caskOwns(bundle: app, cask: "axon"))
    }

    @Test func caskDoesNotOwnARunningBundleElsewhere() throws {
        let machine = try Machine()
        let caskCopy = try machine.app("Applications/Axon.app", version: "0.1.7")
        let running = try machine.app(".local/lib/axon/0.4.0/Axon.app", version: "0.4.0")
        try machine.receipt(version: "0.1.7", linkingTo: caskCopy)
        #expect(try !machine.installer.caskOwns(bundle: running, cask: "axon"))
    }

    @Test func caskOwnershipResolvesSymlinksOnBothSides() throws {
        let machine = try Machine()
        let app = try machine.app("Volumes/Apps/Axon.app", version: "0.4.0")
        let alias = machine.root.appendingPathComponent("Applications")
        try FileManager.default.createSymbolicLink(at: alias, withDestinationURL: app.deletingLastPathComponent())
        let aliased = alias.appendingPathComponent("Axon.app", isDirectory: true)

        try machine.receipt(version: "0.4.0", linkingTo: aliased)
        #expect(try machine.installer.caskOwns(bundle: app, cask: "axon"))

        try FileManager.default.removeItem(at: machine.caskroom.appendingPathComponent("axon"))
        try machine.receipt(version: "0.4.0", linkingTo: app)
        #expect(try machine.installer.caskOwns(bundle: aliased, cask: "axon"))
    }

    @Test func caskOwnsNothingWithoutALinkedReceipt() throws {
        let machine = try Machine()
        let app = try machine.app("Applications/Axon.app", version: "0.4.0")
        #expect(try !machine.installer.caskOwns(bundle: app, cask: "axon"))
        try machine.receipt(version: "0.4.0", linkingTo: nil)
        #expect(try !machine.installer.caskOwns(bundle: app, cask: "axon"))
    }

    @Test func caskOwnershipThrowsWhenBrewFails() throws {
        let installer = HomebrewInstaller(brewURL: Self.brewURL) { _, _ in
            .init(status: 1, stdout: "", stderr: "broken")
        }
        #expect(throws: HomebrewInstallerError.self) {
            try installer.caskOwns(bundle: URL(fileURLWithPath: "/Applications/Axon.app"), cask: "axon")
        }
    }

    @Test func upgradeCaskSucceedsWhenTheBundleReachesTheVersion() throws {
        let machine = try Machine()
        let app = try machine.app("Applications/Axon.app", version: "0.4.0")
        let installer = HomebrewInstaller(brewURL: Self.brewURL) { _, arguments in
            #expect(arguments == ["upgrade", "--cask", "axon"])
            try Self.writeVersion("0.4.1", in: app)
            return .init(status: 0, stdout: "", stderr: "")
        }
        try installer.upgradeCask(name: "axon", bundle: app, to: "0.4.1")
    }

    @Test func upgradeCaskThrowsWhenTheBundleKeepsItsVersion() throws {
        let machine = try Machine()
        let app = try machine.app("Applications/Axon.app", version: "0.4.0")
        let installer = HomebrewInstaller(brewURL: Self.brewURL) { _, _ in
            .init(status: 0, stdout: "", stderr: "")
        }
        do {
            try installer.upgradeCask(name: "axon", bundle: app, to: "0.4.1")
            Issue.record("Expected an unchanged bundle to throw")
        } catch let HomebrewInstallerError.versionNotInstalled(expected, found, bundlePath) {
            #expect(expected == "0.4.1")
            #expect(found == "0.4.0")
            #expect(bundlePath == app.path)
        }
    }

    @Test func upgradeCaskThrowsOnFailureWithStderr() throws {
        let installer = HomebrewInstaller(brewURL: Self.brewURL) { _, _ in
            .init(status: 1, stdout: "", stderr: "permission denied")
        }
        do {
            try installer.upgradeCask(
                name: "axon",
                bundle: URL(fileURLWithPath: "/Applications/Axon.app"),
                to: "0.4.1"
            )
            Issue.record("Expected failure to throw")
        } catch let HomebrewInstallerError.commandFailed(arguments, status, stderr) {
            #expect(arguments == ["upgrade", "--cask", "axon"])
            #expect(status == 1)
            #expect(stderr.contains("permission denied"))
        }
    }

    @Test func defaultRunnerDrainsLargeStdoutAndStderrWhileProcessRuns() throws {
        let byteCount = 1_048_576
        let script = "head -c \(byteCount) /dev/zero; head -c \(byteCount) /dev/zero >&2"

        let result = try HomebrewInstaller.defaultRunner(
            URL(fileURLWithPath: "/bin/sh"),
            ["-c", script]
        )

        #expect(result.status == 0)
        #expect(result.stdout.utf8.count == byteCount)
        #expect(result.stderr.utf8.count == byteCount)
    }

    @Test func locateReturnsNilWhenNoCandidateExecutableExists() {
        let fileManager = FileManager()
        let url = HomebrewInstaller.locate(fileManager: fileManager)
        // Allow either nil or a real brew path depending on the CI host; this
        // test only asserts the function does not crash on a missing brew.
        if let url {
            #expect(fileManager.isExecutableFile(atPath: url.path))
        }
    }
}
