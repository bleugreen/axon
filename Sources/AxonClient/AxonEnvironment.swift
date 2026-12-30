import Foundation

public enum AxonEnvironment {
    public static let defaultSocketPath = "/tmp/axon.sock"

    public static func socketPath(_ environment: [String: String] = ProcessInfo.processInfo.environment) -> String {
        environment["AXON_SOCKET_PATH"] ?? defaultSocketPath
    }
}
