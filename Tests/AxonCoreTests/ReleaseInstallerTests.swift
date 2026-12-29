@testable import AxonClient
import Foundation
import Testing
@testable import AxonCore

// MARK: - Fixtures

/// Builds an Axon.app of `version`, nested editor and CLI included, at `bundleURL`.
private func makeAxonBundle(at bundleURL: URL, version: String, identifier: String = AppBundle.axonDaemonIdentifier) throws {
    let fileManager = FileManager.default

    func writePlist(_ values: [String: Any], to url: URL) throws {
        try fileManager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try PropertyListSerialization.data(fromPropertyList: values, format: .xml, options: 0).write(to: url)
    }

    func writeExecutable(at url: URL) throws {
        try fileManager.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        fileManager.createFile(atPath: url.path, contents: Data("#!/bin/sh\nexit 0\n".utf8))
        try fileManager.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
    }

    try writePlist(
        [
            "CFBundleIdentifier": identifier,
            "CFBundleShortVersionString": version,
            "CFBundleExecutable": "Axon"
        ],
        to: bundleURL.appendingPathComponent("Contents/Info.plist")
    )
    try writeExecutable(at: bundleURL.appendingPathComponent("Contents/MacOS/Axon"))
    try writeExecutable(at: bundleURL.appendingPathComponent(AppBundle.bundledCLIRelativePath))

    let editorURL = bundleURL.appendingPathComponent(AppBundle.nestedEditorRelativePath)
    try writePlist(
        [
            "CFBundleIdentifier": AppBundle.axonEditorIdentifier,
            "CFBundleShortVersionString": version,
            "CFBundleExecutable": "AxonEditor"
        ],
        to: editorURL.appendingPathComponent("Contents/Info.plist")
    )
    try writeExecutable(at: editorURL.appendingPathComponent("Contents/MacOS/AxonEditor"))

    let menuURL = bundleURL.appendingPathComponent(AppBundle.nestedMenuRelativePath)
    try writePlist(
        [
            "CFBundleIdentifier": AppBundle.axonMenuIdentifier,
            "CFBundleShortVersionString": version,
            "CFBundleExecutable": "AxonMenu"
        ],
        to: menuURL.appendingPathComponent("Contents/Info.plist")
    )
    try writeExecutable(at: menuURL.appendingPathComponent("Contents/MacOS/AxonMenu"))
}

@Test func aReleaseBundleMustCarryItsNestedMenuAtTheSameVersion() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("axon-menu-verify-\(UUID().uuidString)", isDirectory: true)
    defer { try? FileManager.default.removeItem(at: root) }
    let bundle = root.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundle, version: "0.4.0")
    let installer = ReleaseInstaller()
    #expect(try installer.verifiedBundle(in: root, expectedVersion: "0.4.0") == bundle)

    let menuPlist = bundle.appendingPathComponent(AppBundle.nestedMenuRelativePath).appendingPathComponent("Contents/Info.plist")
    try PropertyListSerialization.data(
        fromPropertyList: [
            "CFBundleIdentifier": AppBundle.axonMenuIdentifier,
            "CFBundleShortVersionString": "0.3.9",
            "CFBundleExecutable": "AxonMenu"
        ],
        format: .xml,
        options: 0
    ).write(to: menuPlist)
    #expect(throws: ReleaseInstallError.self) {
        try installer.verifiedBundle(in: root, expectedVersion: "0.4.0")
    }

    try FileManager.default.removeItem(at: bundle.appendingPathComponent(AppBundle.nestedMenuRelativePath))
    #expect(throws: ReleaseInstallError.self) {
        try installer.verifiedBundle(in: root, expectedVersion: "0.4.0")
    }
}

/// Packs an Axon.app into a release archive the way `scripts/package-app` does, and returns the
/// archive with the checksum a sidecar would publish for it.
private func makeReleaseArchive(
    version: String,
    in directory: URL,
    altering alter: (URL) throws -> Void = { _ in }
) throws -> (archive: URL, sha256: String) {
    let stage = directory.appendingPathComponent("stage-\(version)", isDirectory: true)
    try FileManager.default.createDirectory(at: stage, withIntermediateDirectories: true)
    let bundleURL = stage.appendingPathComponent("Axon.app")
    try makeAxonBundle(at: bundleURL, version: version)
    try alter(bundleURL)

    let archive = directory.appendingPathComponent("Axon-\(version)-macos-aarch64.zip")
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
    process.arguments = ["-c", "-k", "--norsrc", "--noextattr", "--keepParent", "Axon.app", archive.path]
    process.currentDirectoryURL = stage
    try process.run()
    process.waitUntilExit()
    #expect(process.terminationStatus == 0)

    return (archive, try ReleaseInstaller.sha256(ofFileAt: archive))
}

private func update(version: String, assets: Bool = true) -> ReleaseUpdate {
    ReleaseUpdate(
        currentVersion: "0.3.4",
        latestVersion: version,
        releaseURL: URL(string: "https://github.com/bleugreen/axon/releases/tag/v\(version)")!,
        assetURL: assets ? URL(string: "https://example.test/Axon-\(version)-macos-aarch64.zip") : nil,
        checksumURL: assets ? URL(string: "https://example.test/Axon-\(version)-macos-aarch64.zip.sha256") : nil,
        isUpdateAvailable: true
    )
}

/// An installer that serves a prepared archive and sidecar, and trusts the signature.
///
/// Signature verification anchors to the running process's own signature, which a test binary does
/// not have; every other gate is exercised for real.
private func installer(archive: URL, sidecar: String) -> ReleaseInstaller {
    ReleaseInstaller(
        fetch: { _ in Data(sidecar.utf8) },
        download: { _, destination, progress in
            try FileManager.default.copyItem(at: archive, to: destination)
            progress(1)
        },
        verifySignature: { _ in }
    )
}

private func temporaryDirectory(_ name: String) throws -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("axon-\(name)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

// MARK: - Layout detection

@Test func installLayoutClaimsAVersionedRootOnlyWithAxonsMarker() throws {
    let root = try temporaryDirectory("layout")
    defer { try? FileManager.default.removeItem(at: root) }

    let versionDirectory = root.appendingPathComponent("0.3.5", isDirectory: true)
    let bundleURL = versionDirectory.appendingPathComponent("Axon.app", isDirectory: true)
    try FileManager.default.createDirectory(at: bundleURL, withIntermediateDirectories: true)

    // Version-shaped but unmarked: this is not a directory Axon created, so it is not claimed.
    #expect(InstallLayout.detect(bundleURL: bundleURL) == .fixedLocation(bundleURL: bundleURL.standardizedFileURL))

    try Data("0.3.5\n".utf8).write(to: versionDirectory.appendingPathComponent(InstallLayout.markerName))
    #expect(InstallLayout.detect(bundleURL: bundleURL) == .versioned(root: root.standardizedFileURL, version: "0.3.5"))
}

@Test func installLayoutTreatsDraggedInstallsAsFixedLocations() {
    let applications = URL(fileURLWithPath: "/Applications/Axon.app")
    #expect(InstallLayout.detect(bundleURL: applications) == .fixedLocation(bundleURL: applications))

    let arbitrary = URL(fileURLWithPath: "/Users/someone/Desktop/Axon.app")
    #expect(InstallLayout.detect(bundleURL: arbitrary) == .fixedLocation(bundleURL: arbitrary))
}

@Test func versionShapedNamesExcludeEverythingThatIsNotARelease() {
    #expect(InstallLayout.isVersionShaped("0.3.5"))
    #expect(InstallLayout.isVersionShaped("1.0.0-rc.1"))
    #expect(!InstallLayout.isVersionShaped("current"))
    #expect(!InstallLayout.isVersionShaped("bin"))
    #expect(!InstallLayout.isVersionShaped("035"))
    #expect(!InstallLayout.isVersionShaped("v0.3.5"))
    #expect(!InstallLayout.isVersionShaped("0.3.5 copy"))
}

// MARK: - Verification

@Test func checksumParsingTakesTheFirstFieldAndRejectsMalformedSidecars() throws {
    let digest = String(repeating: "a", count: 64)
    #expect(try ReleaseInstaller.checksum(fromSidecar: Data("\(digest)  Axon.zip\n".utf8)) == digest)
    #expect(try ReleaseInstaller.checksum(fromSidecar: Data("\(digest.uppercased())  Axon.zip\n".utf8)) == digest)

    for malformed in ["", "not-a-digest  Axon.zip", String(repeating: "a", count: 63)] {
        #expect(throws: ReleaseInstallError.self) {
            try ReleaseInstaller.checksum(fromSidecar: Data(malformed.utf8))
        }
    }
}

@Test func installRefusesAReleaseWithNoMacOSAsset() async throws {
    let root = try temporaryDirectory("no-asset")
    defer { try? FileManager.default.removeItem(at: root) }
    let bundleURL = root.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.3.4")

    await #expect(throws: ReleaseInstallError.self) {
        _ = try await installer(archive: root, sidecar: "")
            .install(update: update(version: "0.3.5", assets: false), replacing: bundleURL)
    }
    #expect(AppBundle.shortVersion(of: bundleURL) == "0.3.4")
}

@Test func installRefusesAndChangesNothingWhenTheChecksumDoesNotMatch() async throws {
    let workspace = try temporaryDirectory("checksum")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let bundleURL = workspace.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.3.4")
    let release = try makeReleaseArchive(version: "0.3.5", in: workspace)

    let wrongDigest = String(repeating: "b", count: 64)
    await #expect(throws: ReleaseInstallError.self) {
        _ = try await installer(archive: release.archive, sidecar: "\(wrongDigest)  archive.zip\n")
            .install(update: update(version: "0.3.5"), replacing: bundleURL)
    }
    #expect(AppBundle.shortVersion(of: bundleURL) == "0.3.4")
}

@Test func installRefusesAnArchiveWhoseRootIsNotAnAxonBundle() async throws {
    let workspace = try temporaryDirectory("layout-refusal")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let installTarget = workspace.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: installTarget, version: "0.3.4")

    // A version directory holding the app, which is the pre-nesting archive shape.
    let stage = workspace.appendingPathComponent("stage", isDirectory: true)
    let nested = stage.appendingPathComponent("Axon-0.3.5", isDirectory: true)
    try FileManager.default.createDirectory(at: nested, withIntermediateDirectories: true)
    try makeAxonBundle(at: nested.appendingPathComponent("Axon.app"), version: "0.3.5")
    let archive = workspace.appendingPathComponent("bad.zip")
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
    process.arguments = ["-c", "-k", "--keepParent", "Axon-0.3.5", archive.path]
    process.currentDirectoryURL = stage
    try process.run()
    process.waitUntilExit()

    let digest = try ReleaseInstaller.sha256(ofFileAt: archive)
    await #expect(throws: ReleaseInstallError.self) {
        _ = try await installer(archive: archive, sidecar: "\(digest)  bad.zip\n")
            .install(update: update(version: "0.3.5"), replacing: installTarget)
    }
    #expect(AppBundle.shortVersion(of: installTarget) == "0.3.4")
}

@Test func installRefusesAnArchiveThatReportsADifferentVersion() async throws {
    let workspace = try temporaryDirectory("version-skew")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let bundleURL = workspace.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.3.4")
    let release = try makeReleaseArchive(version: "0.3.5", in: workspace)

    await #expect(throws: ReleaseInstallError.self) {
        _ = try await installer(archive: release.archive, sidecar: "\(release.sha256)  archive.zip\n")
            .install(update: update(version: "0.3.6"), replacing: bundleURL)
    }
    #expect(AppBundle.shortVersion(of: bundleURL) == "0.3.4")
}

// MARK: - The optional editor

private func removeEditor(from bundleURL: URL) throws {
    try FileManager.default.removeItem(at: bundleURL.appendingPathComponent(AppBundle.nestedEditorRelativePath))
}

/// Leaves a searchable directory where an executable was, which `isExecutableFile` alone accepts.
private func replaceWithDirectory(_ url: URL) throws {
    try FileManager.default.removeItem(at: url)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: false)
    #expect(FileManager.default.isExecutableFile(atPath: url.path))
}

private func rewritePlist(of bundleURL: URL, setting key: String, to value: String) throws {
    let url = bundleURL.appendingPathComponent("Contents/Info.plist")
    var plist = try #require(
        PropertyListSerialization.propertyList(from: Data(contentsOf: url), format: nil) as? [String: Any]
    )
    plist[key] = value
    try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0).write(to: url)
}

@Test(arguments: [false, true])
func installAcceptsAReleaseWithoutAnEditor(versionedLayout: Bool) async throws {
    let workspace = try temporaryDirectory("no-editor")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let currentDirectory = workspace.appendingPathComponent("axon/0.4.1", isDirectory: true)
    let bundleURL = currentDirectory.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.4.1")
    if versionedLayout {
        try Data("0.4.1\n".utf8).write(to: currentDirectory.appendingPathComponent(InstallLayout.markerName))
    }
    let release = try makeReleaseArchive(version: "0.5.0", in: workspace, altering: removeEditor)

    let installed = try await installer(archive: release.archive, sidecar: "\(release.sha256)  archive.zip\n")
        .install(update: update(version: "0.5.0"), replacing: bundleURL)

    let expected = versionedLayout ? workspace.appendingPathComponent("axon/0.5.0/Axon.app") : bundleURL
    #expect(installed.bundleURL.path == expected.path)
    #expect(AppBundle.shortVersion(of: expected) == "0.5.0")
    #expect(AppBundle.pairedMenuURL(beside: expected) != nil)
    // A swap in place must not leave the old release's editor inside the new bundle.
    #expect(!AppBundle.containsNestedEditor(expected))
}

enum BrokenEditor: CaseIterable {
    case otherVersion, otherIdentifier, notExecutable, directoryAsBinary, deletedBinary, danglingLink

    func apply(to bundleURL: URL) throws {
        let editorURL = bundleURL.appendingPathComponent(AppBundle.nestedEditorRelativePath)
        switch self {
        case .otherVersion:
            try rewritePlist(of: editorURL, setting: "CFBundleShortVersionString", to: "0.4.0")
        case .otherIdentifier:
            try rewritePlist(of: editorURL, setting: "CFBundleIdentifier", to: "com.example.editor")
        case .notExecutable:
            try FileManager.default.setAttributes(
                [.posixPermissions: 0o644],
                ofItemAtPath: editorURL.appendingPathComponent("Contents/MacOS/AxonEditor").path
            )
        case .directoryAsBinary:
            try replaceWithDirectory(editorURL.appendingPathComponent("Contents/MacOS/AxonEditor"))
        case .deletedBinary:
            try FileManager.default.removeItem(at: editorURL.appendingPathComponent("Contents/MacOS/AxonEditor"))
        case .danglingLink:
            try FileManager.default.removeItem(at: editorURL)
            try FileManager.default.createSymbolicLink(atPath: editorURL.path, withDestinationPath: "Missing.app")
        }
    }
}

@Test(arguments: BrokenEditor.allCases)
func installRefusesAReleaseWhoseEditorDoesNotMatch(_ broken: BrokenEditor) async throws {
    let workspace = try temporaryDirectory("broken-editor")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let bundleURL = workspace.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.4.1")
    let release = try makeReleaseArchive(version: "0.4.2", in: workspace, altering: broken.apply)

    let error = await #expect(throws: ReleaseInstallError.self) {
        _ = try await installer(archive: release.archive, sidecar: "\(release.sha256)  archive.zip\n")
            .install(update: update(version: "0.4.2"), replacing: bundleURL)
    }
    #expect(error?.description.contains("Axon Editor.app does not match") == true)
    #expect(AppBundle.shortVersion(of: bundleURL) == "0.4.1")
}

enum MissingRequirement: CaseIterable {
    case menu, cli, mainExecutable, identifier, version
    case menuBinary, menuBinaryIsDirectory, cliIsDirectory, mainExecutableIsDirectory

    var refusal: String {
        switch self {
        case .menu, .menuBinary, .menuBinaryIsDirectory: "Axon Menu.app"
        case .cli, .cliIsDirectory: AppBundle.bundledCLIRelativePath
        case .mainExecutable, .mainExecutableIsDirectory, .identifier: "identity and main executable"
        case .version: "reports version 0.4.9"
        }
    }

    func apply(to bundleURL: URL) throws {
        let fileManager = FileManager.default
        let menuBinary = bundleURL.appendingPathComponent(AppBundle.nestedMenuRelativePath)
            .appendingPathComponent("Contents/MacOS/AxonMenu")
        switch self {
        case .menuBinary:
            try fileManager.removeItem(at: menuBinary)
        case .menuBinaryIsDirectory:
            try replaceWithDirectory(menuBinary)
        case .cliIsDirectory:
            try replaceWithDirectory(bundleURL.appendingPathComponent(AppBundle.bundledCLIRelativePath))
        case .mainExecutableIsDirectory:
            try replaceWithDirectory(bundleURL.appendingPathComponent("Contents/MacOS/Axon"))
        case .menu:
            try fileManager.removeItem(at: bundleURL.appendingPathComponent(AppBundle.nestedMenuRelativePath))
        case .cli:
            try fileManager.removeItem(at: bundleURL.appendingPathComponent(AppBundle.bundledCLIRelativePath))
        case .mainExecutable:
            try fileManager.removeItem(at: bundleURL.appendingPathComponent("Contents/MacOS/Axon"))
        case .identifier:
            try rewritePlist(of: bundleURL, setting: "CFBundleIdentifier", to: "com.example.axon")
        case .version:
            let menuURL = bundleURL.appendingPathComponent(AppBundle.nestedMenuRelativePath)
            for bundle in [bundleURL, menuURL] {
                try rewritePlist(of: bundle, setting: "CFBundleShortVersionString", to: "0.4.9")
            }
        }
    }
}

@Test(arguments: MissingRequirement.allCases)
func aReleaseWithoutAnEditorStillNeedsEverythingElse(_ missing: MissingRequirement) throws {
    let root = try temporaryDirectory("no-editor-requirements")
    defer { try? FileManager.default.removeItem(at: root) }
    let bundleURL = root.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.5.0")
    try removeEditor(from: bundleURL)
    try missing.apply(to: bundleURL)

    let error = #expect(throws: ReleaseInstallError.self) {
        try ReleaseInstaller().verifiedBundle(in: root, expectedVersion: "0.5.0")
    }
    #expect(error?.description.contains(missing.refusal) == true)
}

/// Fails every lookup of the nested editor with `error`, and behaves normally otherwise.
private final class EditorLookupFailure: FileManager, @unchecked Sendable {
    private let error: CocoaError

    init(_ code: CocoaError.Code) {
        error = CocoaError(code)
        super.init()
    }

    override func attributesOfItem(atPath path: String) throws -> [FileAttributeKey: Any] {
        guard !path.hasSuffix(AppBundle.nestedEditorRelativePath) else { throw error }
        return try super.attributesOfItem(atPath: path)
    }
}

@Test func anEditorLookupThatFailsIsNotAnAbsentEditor() throws {
    let root = try temporaryDirectory("editor-lookup")
    defer { try? FileManager.default.removeItem(at: root) }
    let bundleURL = root.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.5.0")
    try removeEditor(from: bundleURL)

    let absent = ReleaseInstaller(fileManager: EditorLookupFailure(.fileReadNoSuchFile))
    #expect(try absent.verifiedBundle(in: root, expectedVersion: "0.5.0") == bundleURL)

    let unreadable = ReleaseInstaller(fileManager: EditorLookupFailure(.fileReadNoPermission))
    let error = #expect(throws: ReleaseInstallError.self) {
        try unreadable.verifiedBundle(in: root, expectedVersion: "0.5.0")
    }
    #expect(error?.description.contains("Axon Editor.app") == true)

    // The same distinction with errors the file system itself reports.
    #expect(!AppBundle.containsNestedEditor(bundleURL))
    let applications = bundleURL.appendingPathComponent(AppBundle.nestedEditorRelativePath).deletingLastPathComponent()
    try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: applications.path)
    defer { try? FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: applications.path) }
    #expect(AppBundle.containsNestedEditor(bundleURL))
}

@Test func anExecutableMayBeALinkToARegularFileButNotToADirectory() throws {
    let root = try temporaryDirectory("executable-links")
    defer { try? FileManager.default.removeItem(at: root) }
    let link = root.appendingPathComponent("link").path
    for (destination, accepted) in [("/bin/sh", true), ("/bin", false), ("/nonexistent-axon", false)] {
        try FileManager.default.createSymbolicLink(atPath: link, withDestinationPath: destination)
        #expect(AppBundle.isExecutableRegularFile(atPath: link) == accepted, "\(destination)")
        try FileManager.default.removeItem(atPath: link)
    }
}

@Test func onlyAMismatchedEditorIsBlamedOnTheInstall() throws {
    let root = try temporaryDirectory("editor-message")
    defer { try? FileManager.default.removeItem(at: root) }
    let bundleURL = root.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.4.1")

    try BrokenEditor.otherVersion.apply(to: bundleURL)
    #expect(AppBundle.editorUnavailableMessage(beside: bundleURL).contains("Reinstall Axon"))

    try removeEditor(from: bundleURL)
    let absent = AppBundle.editorUnavailableMessage(beside: bundleURL)
    #expect(absent.contains("does not include Axon Editor.app"))
    #expect(!absent.contains("Reinstall"))
}

// MARK: - Placement

@Test func installReplacesABundleInPlaceAtAFixedLocation() async throws {
    let workspace = try temporaryDirectory("fixed-location")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let applications = workspace.appendingPathComponent("Applications", isDirectory: true)
    try FileManager.default.createDirectory(at: applications, withIntermediateDirectories: true)
    let bundleURL = applications.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.3.4")
    let release = try makeReleaseArchive(version: "0.3.5", in: workspace)

    let installed = try await installer(archive: release.archive, sidecar: "\(release.sha256)  archive.zip\n")
        .install(update: update(version: "0.3.5"), replacing: bundleURL)

    #expect(installed.bundleURL.path == bundleURL.path)
    #expect(installed.version == "0.3.5")
    #expect(AppBundle.shortVersion(of: bundleURL) == "0.3.5")
    #expect(FileManager.default.isExecutableFile(atPath: installed.cliURL.path))
    #expect(AppBundle.pairedEditorURL(beside: bundleURL) != nil)
    // No staging directory and no backup copy survives a successful swap. Asserted as the
    // property rather than as an exact directory listing, which incidental files would break
    // without anything being wrong.
    let leftovers = try FileManager.default.contentsOfDirectory(atPath: applications.path)
    #expect(!leftovers.contains { $0.hasPrefix(".axon-update-") })
    #expect(!leftovers.contains { $0.hasSuffix(".axon-previous") })
}

@Test func installAddsACompleteVersionDirectoryBesideTheCurrentOne() async throws {
    let workspace = try temporaryDirectory("versioned")
    defer { try? FileManager.default.removeItem(at: workspace) }
    let root = workspace.appendingPathComponent("axon", isDirectory: true)
    let currentDirectory = root.appendingPathComponent("0.3.4", isDirectory: true)
    try FileManager.default.createDirectory(at: currentDirectory, withIntermediateDirectories: true)
    let bundleURL = currentDirectory.appendingPathComponent("Axon.app", isDirectory: true)
    try makeAxonBundle(at: bundleURL, version: "0.3.4")
    try Data("0.3.4\n".utf8).write(to: currentDirectory.appendingPathComponent(InstallLayout.markerName))
    let release = try makeReleaseArchive(version: "0.3.5", in: workspace)

    let installed = try await installer(archive: release.archive, sidecar: "\(release.sha256)  archive.zip\n")
        .install(update: update(version: "0.3.5"), replacing: bundleURL)

    let expected = root.appendingPathComponent("0.3.5/Axon.app")
    #expect(installed.bundleURL.path == expected.path)
    #expect(AppBundle.shortVersion(of: expected) == "0.3.5")
    // Complete the moment it is visible: the marker rides in before the rename.
    #expect(FileManager.default.fileExists(atPath: root.appendingPathComponent("0.3.5/\(InstallLayout.markerName)").path))
    // The previous release is left for pruning to decide about, not deleted mid-update.
    #expect(FileManager.default.fileExists(atPath: bundleURL.path))
    #expect(!FileManager.default.fileExists(atPath: root.appendingPathComponent("0.3.5.installing").path))
}

// MARK: - Pruning

@Test func pruningKeepsTheCurrentAndPreviousReleasesAndRefusesEverythingProtected() throws {
    let root = try temporaryDirectory("prune")
    defer { try? FileManager.default.removeItem(at: root) }

    func makeInstall(_ version: String, marked: Bool = true) throws {
        let directory = root.appendingPathComponent(version, isDirectory: true)
        try FileManager.default.createDirectory(
            at: directory.appendingPathComponent("Axon.app"),
            withIntermediateDirectories: true
        )
        if marked {
            try Data("\(version)\n".utf8).write(to: directory.appendingPathComponent(InstallLayout.markerName))
        }
    }

    for version in ["0.2.1", "0.3.3", "0.3.4", "0.3.5"] {
        try makeInstall(version)
    }
    // A bench layout Axon did not create: no marker, so never a candidate.
    try makeInstall("0.3.9", marked: false)
    try FileManager.default.createDirectory(at: root.appendingPathComponent("bin"), withIntermediateDirectories: true)

    let running = root.appendingPathComponent("0.3.5/Axon.app").path
    let superseded = InstallPruning.superseded(root: root, protecting: [running])
    #expect(superseded.map(\.lastPathComponent) == ["0.2.1", "0.3.3"])

    // The registration is protected no matter how old the directory holding it is.
    let registered = root.appendingPathComponent("0.2.1/Axon.app/Contents/MacOS/Axon").path
    let withRegistrationProtected = InstallPruning.superseded(root: root, protecting: [running, registered])
    #expect(withRegistrationProtected.map(\.lastPathComponent) == ["0.3.3"])

    // Orphans are every complete install nothing points at, however recent.
    let orphans = InstallPruning.orphaned(root: root, referencedPaths: [running])
    #expect(orphans.map(\.lastPathComponent) == ["0.3.4", "0.3.3", "0.2.1"])
}

// MARK: - The update finisher

@Test func updateFinisherRunsDaemonInstallOnceAndIsNeverKeptAlive() {
    let configuration = LaunchAgentConfiguration.updateFinisher(cliPath: "/Applications/Axon.app/Contents/Resources/bin/axon")
    let plist = configuration.propertyListObject

    #expect(configuration.label == "dev.axon.updater")
    #expect(plist["Label"] as? String == "dev.axon.updater")
    #expect(plist["ProgramArguments"] as? [String] == [
        "/Applications/Axon.app/Contents/Resources/bin/axon", "daemon", "install"
    ])
    #expect(plist["RunAtLoad"] as? Bool == true)
    // A finisher that could be restarted would loop on a failure it cannot fix.
    #expect(plist["KeepAlive"] as? Bool == false)
    #expect((plist["StandardOutPath"] as? String)?.hasSuffix("updater.out.log") == true)
}

@Test func daemonRegistrationKeepsItsOwnLabelAndSupervision() {
    let configuration = LaunchAgentConfiguration(
        program: DaemonProgram(executablePath: "/Applications/Axon.app/Contents/MacOS/Axon", identity: .appBundle(identifier: AppBundle.axonDaemonIdentifier))
    )

    #expect(configuration.label == "dev.axon.daemon")
    #expect(configuration.propertyListObject["KeepAlive"] as? Bool == true)
    #expect(configuration.propertyListObject["ProgramArguments"] as? [String] == [
        "/Applications/Axon.app/Contents/MacOS/Axon"
    ])
}

@Test func reapingTheUpdateFinisherIsIdempotent() throws {
    let directory = try temporaryDirectory("reap")
    defer { try? FileManager.default.removeItem(at: directory) }
    let plistPath = directory.appendingPathComponent("dev.axon.updater.plist")
    try Data("placeholder".utf8).write(to: plistPath)

    // A `print` that names no pid is a finisher that is not running, so each reap goes on to boot
    // the job out.
    var commands: [[String]] = []
    let record: ([String]) throws -> ProcessResult = { arguments in
        commands.append(arguments)
        return ProcessResult(exitCode: 0)
    }

    LaunchAgentManager.reapUpdateFinisher(plistPath: plistPath, runProcess: record)
    #expect(!FileManager.default.fileExists(atPath: plistPath.path))

    // Nothing left to reap, and nothing thrown for it.
    LaunchAgentManager.reapUpdateFinisher(plistPath: plistPath, runProcess: record)
    #expect(commands.map(\.first) == ["print", "bootout", "print", "bootout"])
    #expect(commands.allSatisfy { $0.last?.hasSuffix("/dev.axon.updater") == true })
}
