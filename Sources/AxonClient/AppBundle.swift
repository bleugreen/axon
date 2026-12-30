import Foundation

/// A macOS `.app` bundle on disk, found from a path inside it.
///
/// Axon ships one bundle. It holds the Rust daemon at `Contents/MacOS/Axon`, the Rust CLI at
/// `Contents/Resources/bin/axon` with its Swift lifecycle helper in `Contents/Resources/libexec`,
/// and one nested app, the menu bar shell at
/// `Contents/Library/Applications/Axon Menu.app`. More than one decision depends on finding one of
/// these from another — the menu from the daemon, the CLI from the menu, and the identity
/// `daemon install` registers — so the walks live here rather than once per caller.
public struct AppBundle: Equatable, Sendable {
    /// The identifier of Axon's own daemon app bundle.
    ///
    /// Three modules assert this string independently — the CLI locating the running app, the app
    /// declaring itself, and `DaemonProgram` deciding whose privacy grants a registration may
    /// inherit — so it lives in one place rather than three that can drift apart.
    public static let axonDaemonIdentifier = "com.bleugreen.axon"

    /// The relative path of the CLI inside the daemon bundle.
    public static let bundledCLIRelativePath = "Contents/Resources/bin/axon"

    /// The identifier of the nested menu shell bundle.
    public static let axonMenuIdentifier = "com.bleugreen.axon.menu"

    /// Where the menu shell lives inside the daemon bundle.
    ///
    /// `Contents/Library/Applications` is the location macOS reserves for a nested application, and
    /// nesting is what makes the pair inseparable: one bundle to drag, one bundle to replace, and
    /// no way for the daemon and the menu to reach different versions.
    ///
    /// Not in `Contents/MacOS`: a second executable there is attributed to the outer bundle's
    /// identity by nothing, and becomes a privacy subject keyed by its path. A nested application
    /// is its own subject, which is what lets the shell hold no grant at all.
    public static let nestedMenuRelativePath = "Contents/Library/Applications/Axon Menu.app"

    /// The `.app` that encloses a bundle nested at `Contents/Library/Applications`, by shape alone.
    ///
    /// Identity is left to the caller, because the menu shell must also run inside a bench bundle
    /// that carries a different identifier.
    public static func enclosingApp(ofNested nestedBundleURL: URL) -> URL? {
        var enclosing = nestedBundleURL.standardizedFileURL
        // <Nested>.app / Applications / Library / Contents -> the enclosing .app
        for _ in 0..<4 {
            enclosing.deleteLastPathComponent()
        }
        guard enclosing.pathExtension == "app",
              nestedBundleURL.standardizedFileURL.deletingLastPathComponent().path
                == enclosing.appendingPathComponent("Contents/Library/Applications").path
        else {
            return nil
        }
        return enclosing
    }

    /// Whether `path` is a regular file this user may execute, following symlinks.
    ///
    /// `FileManager.isExecutableFile` alone also accepts a searchable directory, which would let a
    /// directory stand in for a bundle's binary.
    public static func isExecutableRegularFile(atPath path: String, fileManager: FileManager = .default) -> Bool {
        let resolved = URL(fileURLWithPath: path).resolvingSymlinksInPath().path
        let type = (try? fileManager.attributesOfItem(atPath: resolved))?[.type] as? FileAttributeType
        return type == .typeRegular && fileManager.isExecutableFile(atPath: resolved)
    }

    /// The menu shell nested inside a daemon bundle, only when both halves identify as Axon and
    /// declare the same release version. Nesting makes version skew impossible to produce by
    /// installation, but the guards still catch a bundle that was corrupted or assembled by hand.
    public static func pairedMenuURL(
        beside daemonBundleURL: URL,
        fileManager: FileManager = .default
    ) -> URL? {
        let menuURL = daemonBundleURL.appendingPathComponent(nestedMenuRelativePath, isDirectory: true)
        guard fileManager.fileExists(atPath: menuURL.path),
              let daemonInfo = infoDictionary(at: daemonBundleURL.appendingPathComponent("Contents/Info.plist")),
              let menuInfo = infoDictionary(at: menuURL.appendingPathComponent("Contents/Info.plist")),
              daemonInfo["CFBundleIdentifier"] as? String == axonDaemonIdentifier,
              menuInfo["CFBundleIdentifier"] as? String == axonMenuIdentifier,
              let daemonVersion = daemonInfo["CFBundleShortVersionString"] as? String,
              !daemonVersion.isEmpty,
              menuInfo["CFBundleShortVersionString"] as? String == daemonVersion,
              let executable = menuInfo["CFBundleExecutable"] as? String,
              isExecutableRegularFile(
                  atPath: menuURL.appendingPathComponent("Contents/MacOS/\(executable)").path,
                  fileManager: fileManager
              )
        else {
            return nil
        }
        return menuURL
    }

    /// `CFBundleShortVersionString` of the bundle at `bundleURL`, when it declares one.
    public static func shortVersion(of bundleURL: URL) -> String? {
        infoDictionary(at: bundleURL.appendingPathComponent("Contents/Info.plist"))?["CFBundleShortVersionString"] as? String
    }

    /// The bundle directory, such as `/Applications/Axon.app`.
    public let path: String

    /// `CFBundleIdentifier`, when the bundle declares one.
    public let identifier: String?

    /// `Contents/MacOS/<CFBundleExecutable>`, when the plist names one and that is an executable file.
    ///
    /// This is the one executable macOS attributes to the bundle. A privacy grant recorded against
    /// it is keyed by bundle identity; a grant recorded against any other executable in the same
    /// bundle is keyed by that executable's absolute path.
    public let mainExecutablePath: String?

    /// The innermost `.app` directory containing `path`, if there is one.
    public static func enclosing(_ path: String, fileManager: FileManager = .default) -> AppBundle? {
        var url = URL(fileURLWithPath: path).deletingLastPathComponent()
        while url.path != "/" {
            if url.pathExtension == "app" {
                return AppBundle(existingBundleURL: url, fileManager: fileManager)
            }
            url.deleteLastPathComponent()
        }
        return nil
    }

    /// The bundle at `bundleURL`, or nil when nothing there declares itself one.
    public init?(bundleURL: URL, fileManager: FileManager = .default) {
        guard Self.infoDictionary(at: bundleURL.appendingPathComponent("Contents/Info.plist")) != nil else {
            return nil
        }
        self.init(existingBundleURL: bundleURL, fileManager: fileManager)
    }

    private init(existingBundleURL bundleURL: URL, fileManager: FileManager) {
        path = bundleURL.path
        let info = Self.infoDictionary(at: bundleURL.appendingPathComponent("Contents/Info.plist"))
        identifier = info?["CFBundleIdentifier"] as? String
        mainExecutablePath = (info?["CFBundleExecutable"] as? String)
            .map { bundleURL.appendingPathComponent("Contents/MacOS/\($0)").path }
            .flatMap { Self.isExecutableRegularFile(atPath: $0, fileManager: fileManager) ? $0 : nil }
    }

    private static func infoDictionary(at url: URL) -> [String: Any]? {
        guard
            let data = try? Data(contentsOf: url),
            let plist = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil)
        else {
            return nil
        }
        return plist as? [String: Any]
    }
}
