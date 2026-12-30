import AxonClient
import Darwin
import Foundation

/// The one launchd job the menu starts: `dev.axon.updater`, which finishes an update or a switch to
/// this copy by running the new bundle's `axon daemon install` once.
///
/// Registering unloads `dev.axon.menu`, and the menu that asked for it is that job's process, so it
/// cannot live to see the install through. A separate job can. Everything the install does, the
/// daemon's and the menu's own jobs included, belongs to the CLI (`rust/axon-cli/src/macos`).
enum UpdateFinisher {
    /// `launchctl` with these arguments: its exit code, and what it printed.
    typealias Launchctl = ([String]) throws -> (exitCode: Int32, output: String)

    static let label = "dev.axon.updater"
    static var plistURL: URL {
        URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/LaunchAgents/\(label).plist")
    }

    private static var logDirectory: String { "\(NSHomeDirectory())/Library/Logs/Axon" }
    private static var domain: String { "gui/\(getuid())" }

    struct LoadFailed: Error, CustomStringConvertible {
        let exitCode: Int32
        let output: String

        var description: String { "launchctl bootstrap failed with exit code \(exitCode): \(output)" }
    }

    static func propertyList(enclosingBundle: URL, socketPath: String) throws -> Data {
        let cli = enclosingBundle.appendingPathComponent(AppBundle.bundledCLIRelativePath).path
        let job: [String: Any] = [
            "Label": label,
            "ProgramArguments": [cli] + ShellContract.finisherArguments,
            "EnvironmentVariables": ["AXON_SOCKET_PATH": socketPath],
            "RunAtLoad": true,
            // Kept alive, it would repeat a failure it cannot fix.
            "KeepAlive": false,
            "LimitLoadToSessionType": "Aqua",
            "ProcessType": "Interactive",
            "StandardOutPath": "\(logDirectory)/updater.out.log",
            "StandardErrorPath": "\(logDirectory)/updater.err.log"
        ]
        return try PropertyListSerialization.data(fromPropertyList: job, format: .xml, options: 0)
    }

    /// Hands the rest to launchd and returns. The caller need not quit: the install unloads it at the
    /// moment its successor is ready.
    static func arm(
        enclosingBundle: URL,
        socketPath: String,
        plistURL: URL = plistURL,
        launchctl: Launchctl = runLaunchctl
    ) throws {
        let plist = try propertyList(enclosingBundle: enclosingBundle, socketPath: socketPath)
        for directory in [plistURL.deletingLastPathComponent(), URL(fileURLWithPath: logDirectory)] {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        try plist.write(to: plistURL, options: .atomic)

        // An earlier update's job may still be loaded and exited, which makes launchd refuse.
        let bootstrap = ["bootstrap", domain, plistURL.path]
        if try launchctl(bootstrap).exitCode == 0 { return }
        _ = try launchctl(["bootout", "\(domain)/\(label)"])
        let retry = try launchctl(bootstrap)
        if retry.exitCode == 0 { return }
        guard try launchctl(["kickstart", "-k", "\(domain)/\(label)"]).exitCode == 0 else {
            throw LoadFailed(exitCode: retry.exitCode, output: retry.output)
        }
    }

    /// Clears the job an earlier update left, which each menu does as it starts.
    ///
    /// One that is still running is left alone. Its install starts this menu before it is finished, so
    /// that is the usual case, and unloading the job would kill the install part-way through.
    static func reap(plistURL: URL = plistURL, launchctl: Launchctl = runLaunchctl) {
        if let printed = try? launchctl(["print", "\(domain)/\(label)"]), printed.exitCode == 0,
           printed.output.split(separator: "\n").contains(where: {
               $0.trimmingCharacters(in: .whitespaces).hasPrefix("pid = ")
           }) {
            return
        }
        _ = try? launchctl(["bootout", "\(domain)/\(label)"])
        try? FileManager.default.removeItem(at: plistURL)
    }

    static func runLaunchctl(_ arguments: [String]) throws -> (exitCode: Int32, output: String) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        process.arguments = arguments
        let output = Pipe()
        process.standardOutput = output
        process.standardError = output
        try process.run()
        // Read before waiting: a child with more to say than a pipe holds never exits.
        let printed = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        return (process.terminationStatus, String(decoding: printed, as: UTF8.self))
    }
}
