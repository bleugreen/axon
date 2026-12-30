import Foundation

/// Which mechanism replaces the enclosing `Axon.app`. `axon update` decides; the menu asks the user.
enum UpdateRoute: String, Decodable, Sendable {
    /// Homebrew installed the enclosing bundle, so `brew upgrade` replaces it.
    case homebrew
    /// The command downloads, verifies and replaces it.
    case direct
}

/// What `axon update check` found.
struct UpdateCheck: Decodable, Equatable, Sendable {
    let currentVersion: String
    let latestVersion: String
    let updateAvailable: Bool
    let releaseUrl: URL
    var route: UpdateRoute
}

/// One line of what `axon update --json` prints. `rust/axon-cli/src/macos/update.rs` writes them, and
/// both sides are tested against `schema/fixtures/update/events.jsonl`.
enum UpdateEvent: Decodable, Equatable, Sendable {
    case checked(UpdateCheck)
    case downloading(fraction: Double)
    case installing
    case installed(version: String, bundlePath: String)
    /// The route is no longer the one the user agreed to, and nothing was done.
    case routeChanged(UpdateRoute)
    case failed(message: String)

    private enum Key: String, CodingKey {
        case event, fraction, version, bundlePath, route, message
    }

    init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: Key.self)
        switch try values.decode(String.self, forKey: .event) {
        case "checked":
            self = .checked(try UpdateCheck(from: decoder))
        case "downloading":
            self = .downloading(fraction: try values.decode(Double.self, forKey: .fraction))
        case "installing":
            self = .installing
        case "installed":
            self = .installed(
                version: try values.decode(String.self, forKey: .version),
                bundlePath: try values.decode(String.self, forKey: .bundlePath)
            )
        case "routeChanged":
            self = .routeChanged(try values.decode(UpdateRoute.self, forKey: .route))
        case "failed":
            self = .failed(message: try values.decode(String.self, forKey: .message))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .event, in: values, debugDescription: "unknown event \(other)")
        }
    }
}

/// Runs the enclosing bundle's `axon update`, which finds, verifies and places releases. The menu only
/// shows what it says, and decides nothing about whether a release can be trusted.
struct UpdateCommand: Sendable {
    struct Failed: Error, CustomStringConvertible {
        let description: String
    }

    enum Outcome: Equatable, Sendable {
        case installed(version: String, bundle: URL)
        case routeChanged(UpdateRoute)
    }

    let cli: URL

    /// Asks for the newest release. `current` is this menu's version, because the CLI on disk may
    /// already be a newer one. Blocks until the command ends, as `install` does.
    func check(current: String) throws -> UpdateCheck {
        guard case let .checked(check) = try run(["check", "--current", current]) else {
            throw Failed(description: "The update check ended without an answer.")
        }
        return check
    }

    func install(
        _ update: UpdateCheck,
        onEvent: @escaping @Sendable (UpdateEvent) -> Void = { _ in }
    ) throws -> Outcome {
        let arguments = [
            "install", "--current", update.currentVersion, "--version", update.latestVersion,
            "--route", update.route.rawValue
        ]
        switch try run(arguments, onEvent: onEvent) {
        case let .installed(version, path):
            return .installed(version: version, bundle: URL(fileURLWithPath: path, isDirectory: true))
        case let .routeChanged(route):
            return .routeChanged(route)
        default:
            throw Failed(description: "The update ended without saying whether it was installed.")
        }
    }

    /// The last event, once the command has ended. If this process goes away first, the command finds
    /// nobody reading and stops, unless it is already placing the bundle.
    private func run(_ arguments: [String], onEvent: (UpdateEvent) -> Void = { _ in }) throws -> UpdateEvent {
        let process = Process()
        process.executableURL = cli
        process.arguments = ["update"] + arguments + ["--json"]
        process.standardInput = FileHandle.nullDevice
        // Its stderr stays this process's, which launchd writes to menu.err.log.
        let output = Pipe()
        process.standardOutput = output
        try process.run()

        var last: UpdateEvent?
        var pending = Data()
        while case let data = output.fileHandleForReading.availableData, !data.isEmpty {
            pending.append(data)
            while let newline = pending.firstIndex(of: UInt8(ascii: "\n")) {
                let line = Data(pending[..<newline])
                pending = Data(pending[pending.index(after: newline)...])
                do {
                    let event = try JSONDecoder().decode(UpdateEvent.self, from: line)
                    last = event
                    onEvent(event)
                } catch {
                    FileHandle.standardError.write(Data("could not read an update event: \(error)\n".utf8))
                }
            }
        }
        process.waitUntilExit()
        switch last {
        case let .failed(message):
            throw Failed(description: message)
        case let event?:
            return event
        case nil:
            throw Failed(description: "\(cli.path) update exited with \(process.terminationStatus) and said nothing.")
        }
    }
}
