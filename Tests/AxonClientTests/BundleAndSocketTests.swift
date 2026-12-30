@testable import AxonClient
import Foundation
import Darwin
import Testing

@Test func socketLineReadTimesOutWhenPeerStalls() throws {
    let descriptors = try socketPair()
    defer {
        close(descriptors.reader)
        close(descriptors.writer)
    }

    do {
        _ = try readLineData(from: descriptors.reader, timeoutSeconds: 0.01, maxBytes: 1024)
        Issue.record("read should time out without a newline")
    } catch SocketError.readTimedOut {
        // Expected.
    } catch {
        Issue.record("unexpected error: \(error)")
    }
}

@Test func pairedMenuRequiresTheShippedIdentityVersionAndExecutable() throws {
    let root = FileManager.default.temporaryDirectory
        .appendingPathComponent("axon-paired-menu-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: root) }
    let daemonURL = root.appendingPathComponent("Axon.app")
    let menuURL = daemonURL.appendingPathComponent(AppBundle.nestedMenuRelativePath)

    try makeAppBundle(at: daemonURL, identifier: AppBundle.axonDaemonIdentifier, version: "0.3.4", executable: "Axon")
    try makeAppBundle(at: menuURL, identifier: AppBundle.axonMenuIdentifier, version: "0.3.4", executable: "AxonMenu")
    #expect(AppBundle.pairedMenuURL(beside: daemonURL)?.path == menuURL.path)

    try makeAppBundle(at: menuURL, identifier: AppBundle.axonMenuIdentifier, version: "0.1.7", executable: "AxonMenu")
    #expect(AppBundle.pairedMenuURL(beside: daemonURL) == nil)

    try makeAppBundle(at: daemonURL, identifier: "com.example.daemon", version: "0.3.4", executable: "Axon")
    try makeAppBundle(at: menuURL, identifier: AppBundle.axonMenuIdentifier, version: "0.3.4", executable: "AxonMenu")
    #expect(AppBundle.pairedMenuURL(beside: daemonURL) == nil)

    try makeAppBundle(at: daemonURL, identifier: AppBundle.axonDaemonIdentifier, version: "0.3.4", executable: "Axon")
    try makeAppBundle(at: menuURL, identifier: "com.example.menu", version: "0.3.4", executable: "AxonMenu")
    #expect(AppBundle.pairedMenuURL(beside: daemonURL) == nil)

    try makeAppBundle(at: menuURL, identifier: AppBundle.axonMenuIdentifier, version: "0.3.4", executable: "AxonMenu")
    try FileManager.default.setAttributes([.posixPermissions: 0o644], ofItemAtPath: menuURL.appendingPathComponent("Contents/MacOS/AxonMenu").path)
    #expect(AppBundle.pairedMenuURL(beside: daemonURL) == nil)

    try FileManager.default.removeItem(at: menuURL)
    #expect(AppBundle.pairedMenuURL(beside: daemonURL) == nil)
}

private func makeAppBundle(at url: URL, identifier: String, version: String, executable: String) throws {
    let executableURL = url.appendingPathComponent("Contents/MacOS/\(executable)")
    try FileManager.default.createDirectory(at: executableURL.deletingLastPathComponent(), withIntermediateDirectories: true)
    let info: [String: Any] = [
        "CFBundleIdentifier": identifier,
        "CFBundleShortVersionString": version,
        "CFBundleExecutable": executable
    ]
    let data = try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
    try data.write(to: url.appendingPathComponent("Contents/Info.plist"))
    FileManager.default.createFile(atPath: executableURL.path, contents: Data())
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: executableURL.path)
}

@Test func socketLineReadRejectsOversizedMessages() throws {
    let descriptors = try socketPair()
    defer {
        close(descriptors.reader)
        close(descriptors.writer)
    }
    try writeAll(Data("abcdef\n".utf8), to: descriptors.writer)

    do {
        _ = try readLineData(from: descriptors.reader, timeoutSeconds: 1.0, maxBytes: 3)
        Issue.record("read should reject oversized messages")
    } catch SocketError.messageTooLarge {
        // Expected.
    } catch {
        Issue.record("unexpected error: \(error)")
    }
}

@Test func socketLineReadReturnsDataBeforeNewline() throws {
    let descriptors = try socketPair()
    defer {
        close(descriptors.reader)
        close(descriptors.writer)
    }
    try writeAll(Data("hello\nignored".utf8), to: descriptors.writer)

    let data = try readLineData(from: descriptors.reader, timeoutSeconds: 1.0, maxBytes: 1024)

    #expect(String(decoding: data, as: UTF8.self) == "hello")
}

private func socketPair() throws -> (reader: Int32, writer: Int32) {
    var descriptors = [Int32](repeating: 0, count: 2)
    guard socketpair(AF_UNIX, SOCK_STREAM, 0, &descriptors) == 0 else {
        throw SocketError.failed("socketpair")
    }
    return (descriptors[0], descriptors[1])
}
