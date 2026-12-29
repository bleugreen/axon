// Bench only; never part of the product or of a pull request.
//
// Runs the ReleaseInstaller and update finisher of the AxonClient it is linked with over an archive
// on disk, the way that release's menu does after a person clicks Update. Only the transport is
// replaced: the checksum, layout, version, signature, Gatekeeper and placement code is the linked
// release's own. It must be signed by the release team, because the installer's requirement is
// "signed by whoever signed me".
//
//   update-bench verify  <archive.zip> <version>
//   update-bench install <archive.zip> <version> <installed Axon.app> <socket path>
import AxonClient
import Foundation

let args = CommandLine.arguments
guard args.count == 4 && args[1] == "verify" || args.count == 6 && args[1] == "install" else {
    FileHandle.standardError.write(Data("usage: update-bench verify|install <archive> <version> [<Axon.app> <socket>]\n".utf8))
    exit(2)
}
let archive = URL(fileURLWithPath: args[2])
let version = args[3]
print("linked AxonClient \(AxonVersion.current)")

let installer = ReleaseInstaller(
    fetch: { _ in try Data(contentsOf: URL(fileURLWithPath: archive.path + ".sha256")) },
    download: { _, destination, progress in
        try FileManager.default.copyItem(at: archive, to: destination)
        progress(1)
    }
)

do {
    if args[1] == "verify" {
        let work = FileManager.default.temporaryDirectory.appendingPathComponent("update-bench-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: work) }
        try FileManager.default.createDirectory(at: work, withIntermediateDirectories: true)
        let expected = try ReleaseInstaller.checksum(fromSidecar: Data(contentsOf: URL(fileURLWithPath: archive.path + ".sha256")))
        guard try ReleaseInstaller.sha256(ofFileAt: archive) == expected else { print("REFUSED: checksum"); exit(1) }
        let ditto = Process()
        ditto.executableURL = URL(fileURLWithPath: "/usr/bin/ditto")
        ditto.arguments = ["-x", "-k", archive.path, work.path]
        try ditto.run()
        ditto.waitUntilExit()
        let bundle = try installer.verifiedBundle(in: work, expectedVersion: version)
        print("layout accepted")
        try ReleaseInstaller.verifyMatchesRunningCode(bundle)
        print("signature and Gatekeeper accepted")
    } else {
        let target = URL(fileURLWithPath: args[4], isDirectory: true)
        let update = ReleaseUpdate(
            currentVersion: AxonVersion.current,
            latestVersion: version,
            releaseURL: archive,
            assetURL: archive,
            checksumURL: URL(fileURLWithPath: archive.path + ".sha256"),
            isUpdateAvailable: true
        )
        let installed = try await installer.install(update: update, replacing: target)
        print("placed \(installed.version) at \(installed.bundleURL.path)")
        try LaunchAgentManager(configuration: .updateFinisher(cliPath: installed.cliURL.path, socketPath: args[5])).start()
        print("finisher armed: \(installed.cliURL.path) daemon install")
    }
} catch {
    print("REFUSED: \(error)")
    exit(1)
}
