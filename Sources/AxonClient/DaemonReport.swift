import Foundation

/// What the daemon answers a `health` request with, and the registration read from its plist.
///
/// This mirrors the parts of `rust/axon-core/src/health.rs` that the menu and the lifecycle helper
/// read. The published status document is composed by the Rust CLI alone.

public struct DaemonProvenance: Codable, Equatable, Sendable {
    public var backend: String
    public var processId: Int
    public var executablePath: String
    public var version: String

    public init(backend: String, processId: Int, executablePath: String, version: String) {
        self.backend = backend
        self.processId = processId
        self.executablePath = executablePath
        self.version = version
    }
}

public enum HealthPlatform: String, Codable, Equatable, Sendable {
    case macos
    case windows
    case linux
}

/// The platform-native mechanism that starts the daemon at login.
public enum RegistrationMechanism: String, Codable, Equatable, Sendable {
    case launchd
    case scheduledTask
    case systemdUser
}

/// The permission gates Axon reports on macOS.
public enum HealthPermission {
    public static let accessibility = "accessibility"
    public static let screenRecording = "screenRecording"
}

public struct RegistrationHealth: Codable, Equatable, Sendable {
    public var registered: Bool
    public var mechanism: RegistrationMechanism
    public var path: String?
    public var reason: String?
    public var detail: String?

    public init(
        registered: Bool,
        mechanism: RegistrationMechanism,
        path: String? = nil,
        reason: String? = nil,
        detail: String? = nil
    ) {
        self.registered = registered
        self.mechanism = mechanism
        self.path = path
        self.reason = reason
        self.detail = detail
    }

    public static func absent(mechanism: RegistrationMechanism = .launchd) -> RegistrationHealth {
        RegistrationHealth(registered: false, mechanism: mechanism, reason: "not-registered")
    }

    public static func present(
        mechanism: RegistrationMechanism = .launchd,
        path: String
    ) -> RegistrationHealth {
        RegistrationHealth(registered: true, mechanism: mechanism, path: path)
    }
}

public struct SessionHealth: Codable, Equatable, Sendable {
    public var interactive: Bool
    public var graphical: Bool
    /// Whether the session's own accessibility switch is on, where the platform has one.
    ///
    /// `nil` is no claim rather than false. macOS has no such switch, so this build never sets it;
    /// it is carried because a Linux document reports `org.a11y.Status.IsEnabled` here, and both
    /// languages parse every health document rather than only their own platform's.
    public var accessibilityEnabled: Bool?
    public var reason: String?
    public var detail: String?

    public init(
        interactive: Bool,
        graphical: Bool,
        accessibilityEnabled: Bool? = nil,
        reason: String? = nil,
        detail: String? = nil
    ) {
        self.interactive = interactive
        self.graphical = graphical
        self.accessibilityEnabled = accessibilityEnabled
        self.reason = reason
        self.detail = detail
    }
}

public struct PermissionState: Codable, Equatable, Sendable {
    public var name: String
    public var granted: Bool
    public var reason: String?
    public var detail: String?

    public init(name: String, granted: Bool, reason: String? = nil, detail: String? = nil) {
        self.name = name
        self.granted = granted
        self.reason = reason
        self.detail = detail
    }
}

/// One capability's usability.
///
/// `capability` is a `String` rather than an enum on purpose: a consumer built against
/// an older vocabulary must still parse a document from a newer Axon that reports a capability it
/// has never heard of.
public struct CapabilityState: Codable, Equatable, Sendable {
    public var capability: String
    public var usable: Bool
    public var reason: String?
    public var restriction: String?

    public init(capability: String, usable: Bool, reason: String? = nil, restriction: String? = nil) {
        self.capability = capability
        self.usable = usable
        self.reason = reason
        self.restriction = restriction
    }
}

/// The daemon-authored answer to a `health` request.
///
/// Internal transport between the daemon and its clients, not the published contract. It
/// carries no registration because the daemon process does not own that fact.
public struct DaemonReport: Codable, Equatable, Sendable {
    public var version: String
    public var platform: HealthPlatform
    /// True only once the daemon is serving requests, never merely because the socket exists.
    public var ready: Bool
    public var processId: Int
    public var endpoint: String
    /// Which implementation owns the endpoint, from a daemon that says. The Rust daemons do; the
    /// Swift daemon does not.
    public var provenance: DaemonProvenance?
    /// The daemon-to-menu-shell contract version (`ShellContract.version`), from a daemon that
    /// serves the menu shell.
    public var shellContract: Int?
    public var session: SessionHealth
    public var permissions: [PermissionState]
    public var capabilities: [CapabilityState]

    public init(
        version: String = AxonVersion.current,
        platform: HealthPlatform = .macos,
        ready: Bool,
        processId: Int,
        endpoint: String,
        provenance: DaemonProvenance? = nil,
        shellContract: Int? = nil,
        session: SessionHealth,
        permissions: [PermissionState],
        capabilities: [CapabilityState]
    ) {
        self.version = version
        self.platform = platform
        self.ready = ready
        self.processId = processId
        self.endpoint = endpoint
        self.provenance = provenance
        self.shellContract = shellContract
        self.session = session
        self.permissions = permissions
        self.capabilities = capabilities
    }
}

public extension DaemonReport {
    /// Reads a report back out of a JSON-RPC result object.
    init(jsonObject: [String: JSONValue]) throws {
        let encoded = try JSONEncoder().encode(JSONValue.object(jsonObject))
        self = try JSONDecoder().decode(DaemonReport.self, from: encoded)
    }
}
