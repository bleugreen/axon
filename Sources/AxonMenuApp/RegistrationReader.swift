import Foundation

/// Where the daemon's login item points, as this bundle's CLI reports it.
enum RegistrationReader {
    struct CommandFailed: Error, CustomStringConvertible {
        let command: String
        let exitCode: Int32

        var description: String { "\(command) exited with \(exitCode)" }
    }

    /// The one field the menu reads. `status_json_says_where_the_registration_points` in
    /// `rust/axon-cli/tests/cli.rs` holds the CLI to it.
    private struct Status: Decodable {
        struct Registration: Decodable {
            let path: String?
        }

        let registration: Registration
    }

    /// Runs `<cli> status --json`. Blocks for as long as the CLI waits for the daemon.
    static func registeredPath(askedOf cli: URL) throws -> String? {
        let process = Process()
        process.executableURL = cli
        process.arguments = ["status", "--json"]
        process.standardInput = FileHandle.nullDevice
        // Its stderr stays this process's, which launchd writes to menu.err.log.
        let output = Pipe()
        process.standardOutput = output
        try process.run()
        let document = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else {
            throw CommandFailed(command: "\(cli.path) status --json", exitCode: process.terminationStatus)
        }
        return try registeredPath(in: document)
    }

    static func registeredPath(in document: Data) throws -> String? {
        try JSONDecoder().decode(Status.self, from: document).registration.path
    }

    /// Says so when the login item runs a daemon outside the bundle this menu is in.
    static func warning(registeredPath: String?, enclosingBundle: URL) -> String? {
        guard let registeredPath, !registeredPath.hasPrefix(enclosingBundle.standardizedFileURL.path + "/") else {
            return nil
        }
        return "Login item points at \(registeredPath)"
    }
}
