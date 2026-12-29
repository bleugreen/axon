import Foundation

public struct AppIdentity: Codable, Equatable, Sendable {
    public let bundleIdentifier: String?
    public let name: String
    public let processIdentifier: Int32

    public init(bundleIdentifier: String?, name: String, processIdentifier: Int32) {
        self.bundleIdentifier = bundleIdentifier
        self.name = name
        self.processIdentifier = processIdentifier
    }
}
