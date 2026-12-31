@testable import AxonMenuApp
import Foundation
import Testing

private let update = UpdateCheck(
    currentVersion: "0.5.0",
    latestVersion: "0.5.1",
    updateAvailable: true,
    releaseUrl: URL(string: "https://github.com/bleugreen/axon/releases/tag/v0.5.1")!,
    route: .direct
)

/// The lines the Rust command is tested to write, in order.
private func fixtureLines() throws -> [String] {
    let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    let fixture = root.appendingPathComponent("schema/fixtures/update/events.jsonl")
    return try String(contentsOf: fixture, encoding: .utf8).split(separator: "\n").map(String.init)
}

/// Gives `body` a command that prints `lines`, exits with `status`, and leaves its arguments in a file
/// beside it.
private func withCommand(
    printing lines: [String],
    exiting status: Int32 = 0,
    _ body: (UpdateCommand, _ arguments: () throws -> String) throws -> Void
) throws {
    let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("axon-update-command-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: directory) }
    try lines.map { $0 + "\n" }.joined()
        .write(to: directory.appendingPathComponent("lines"), atomically: true, encoding: .utf8)
    let cli = directory.appendingPathComponent("axon")
    let script = "#!/bin/sh\ncd '\(directory.path)'\necho \"$@\" > arguments\ncat lines\nexit \(status)\n"
    try script.write(to: cli, atomically: true, encoding: .utf8)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: cli.path)
    try body(UpdateCommand(cli: cli)) {
        try String(contentsOf: directory.appendingPathComponent("arguments"), encoding: .utf8)
    }
}

private final class Events: @unchecked Sendable {
    var seen: [UpdateEvent] = []
}

@Test func everyEventTheCommandWritesIsRead() throws {
    let events = try fixtureLines().map { try JSONDecoder().decode(UpdateEvent.self, from: Data($0.utf8)) }
    #expect(events == [
        .checked(update),
        .downloading(fraction: 0.42),
        .installing,
        .installed(version: "0.5.1", bundlePath: "/Applications/Axon.app"),
        .routeChanged(.homebrew),
        .failed(message: "Checksum verification failed.")
    ])
}

@Test func aCheckAsksAboutThisMenusVersion() throws {
    try withCommand(printing: [fixtureLines()[0]]) { command, arguments in
        let found = try command.check(current: "0.5.0")
        let asked = try arguments()
        #expect(found == update)
        #expect(asked == "update check --current 0.5.0 --json\n")
    }
}

@Test func anInstallAsksForWhatTheUserAgreedToAndReportsProgress() throws {
    let events = Events()
    try withCommand(printing: Array(fixtureLines()[1...3])) { command, arguments in
        let outcome = try command.install(update) { events.seen.append($0) }
        #expect(outcome == .installed(version: "0.5.1", bundle: URL(fileURLWithPath: "/Applications/Axon.app", isDirectory: true)))
        let asked = try arguments()
        #expect(asked == "update install --current 0.5.0 --version 0.5.1 --route direct --json\n")
    }
    #expect(events.seen.prefix(2) == [.downloading(fraction: 0.42), .installing])
}

@Test func aChangedRouteIsAnAnswerToPutToTheUser() throws {
    try withCommand(printing: [fixtureLines()[4]], exiting: 1) { command, _ in
        let outcome = try command.install(update)
        #expect(outcome == .routeChanged(.homebrew))
    }
}

@Test func aRefusalIsShownInTheCommandsOwnWords() throws {
    try withCommand(printing: [fixtureLines()[1], fixtureLines()[5]], exiting: 1) { command, _ in
        let error = #expect(throws: UpdateCommand.Failed.self) { try command.install(update) }
        #expect(error?.description == "Checksum verification failed.")
    }
}

@Test func aCommandThatEndsWithoutAnAnswerInstalledNothingTheMenuCanUse() throws {
    for lines in [[], [try fixtureLines()[2]], ["not json"]] {
        try withCommand(printing: lines, exiting: 9) { command, _ in
            #expect(throws: UpdateCommand.Failed.self) { try command.install(update) }
        }
    }
}
