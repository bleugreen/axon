import Foundation

/// A macOS `.app` bundle on disk, found from a path inside it.
///
/// Axon ships one bundle. It holds two executables — the Rust daemon at `Contents/MacOS/Axon` and
/// the Swift CLI at `Contents/Resources/bin/axon` — and two nested apps under
/// `Contents/Library/Applications`: `Axon Menu.app`, the menu bar shell, and `Axon Editor.app`. More than one decision depends on finding one
/// of these from another — locating the editor from the daemon, the CLI from the editor, and the
/// identity `daemon install` registers — so the walks live here rather than once per caller.
public struct AppBundle: Equatable, Sendable {
    /// The identifier of Axon's own daemon app bundle.
    ///
    /// Three modules assert this string independently — the CLI locating the running app, the app
    /// declaring itself, and `DaemonProgram` deciding whose privacy grants a registration may
    /// inherit — so it lives in one place rather than three that can drift apart.
    public static let axonDaemonIdentifier = "com.bleugreen.axon"

    /// The identifier of the sibling editor app bundle.
    public static let axonEditorIdentifier = "com.bleugreen.axon.editor"

    /// Where the editor lives inside the daemon bundle.
    ///
    /// `Contents/Library/Applications` is the location macOS reserves for a nested application, and
    /// nesting is what makes the pair inseparable: one bundle to drag, one bundle to replace, and
    /// no way for the recorder and the editor to reach different versions.
    public static let nestedEditorRelativePath = "Contents/Library/Applications/Axon Editor.app"

    /// The relative path of the CLI inside the daemon bundle.
    public static let bundledCLIRelativePath = "Contents/Resources/bin/axon"

    /// The identifier of the nested menu shell bundle.
    public static let axonMenuIdentifier = "com.bleugreen.axon.menu"

    /// Where the menu shell lives inside the daemon bundle, beside the editor.
    ///
    /// Not in `Contents/MacOS`: a second executable there is attributed to the outer bundle's
    /// identity by nothing, and becomes a privacy subject keyed by its path. A nested application
    /// is its own subject, which is what lets the shell hold no grant at all.
    public static let nestedMenuRelativePath = "Contents/Library/Applications/Axon Menu.app"

    /// The `.app` that encloses a bundle nested at `Contents/Library/Applications`, by shape alone.
    ///
    /// Identity is left to the caller, because callers want different things: the editor accepts
    /// only Axon's own outer bundle, while the menu shell must also run inside a bench bundle that
    /// carries a different identifier.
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

    /// Returns the editor nested inside a daemon bundle only when both halves identify as Axon and
    /// declare the same release version. Launch Services can retain older registrations for years,
    /// so falling back by bundle identifier would silently pair a current recorder with an
    /// incompatible editor. Nesting makes version skew impossible to produce by installation, but
    /// the guards still catch a bundle that was corrupted or assembled by hand.
    public static func pairedEditorURL(
        beside daemonBundleURL: URL,
        fileManager: FileManager = .default
    ) -> URL? {
        pairedNestedURL(nestedEditorRelativePath, identifier: axonEditorIdentifier, beside: daemonBundleURL, fileManager: fileManager)
    }

    /// Whether anything at all sits where the nested editor belongs, matching or not.
    ///
    /// This tells a release that ships no editor from one whose editor is broken. It does not
    /// follow symlinks, so a dangling link counts as a broken editor rather than an absent one.
    /// Absence lets an update through, so only "no such file" proves it: a lookup that fails any
    /// other way counts as an editor that is there.
    public static func containsNestedEditor(_ daemonBundleURL: URL, fileManager: FileManager = .default) -> Bool {
        let editorURL = daemonBundleURL.appendingPathComponent(nestedEditorRelativePath)
        do {
            _ = try fileManager.attributesOfItem(atPath: editorURL.path)
            return true
        } catch CocoaError.fileReadNoSuchFile {
            return false
        } catch {
            return true
        }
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

    /// What to tell someone who asked for the editor when `pairedEditorURL` found none.
    ///
    /// Reinstalling repairs a mismatched editor, but cannot produce one the release does not ship.
    public static func editorUnavailableMessage(
        beside daemonBundleURL: URL,
        fileManager: FileManager = .default
    ) -> String {
        guard containsNestedEditor(daemonBundleURL, fileManager: fileManager) else {
            return "The Axon at \(daemonBundleURL.path) does not include Axon Editor.app, so it cannot open .axn files in an editor."
        }
        let expected = daemonBundleURL.appendingPathComponent(nestedEditorRelativePath)
        return "The matching Axon Editor.app was not found at \(expected.path). Reinstall Axon to restore the paired applications."
    }

    /// The menu shell nested inside a daemon bundle, by the same rule as the editor: both halves
    /// identify as Axon and declare the same version.
    public static func pairedMenuURL(
        beside daemonBundleURL: URL,
        fileManager: FileManager = .default
    ) -> URL? {
        pairedNestedURL(nestedMenuRelativePath, identifier: axonMenuIdentifier, beside: daemonBundleURL, fileManager: fileManager)
    }

    private static func pairedNestedURL(
        _ relativePath: String,
        identifier: String,
        beside daemonBundleURL: URL,
        fileManager: FileManager
    ) -> URL? {
        let nestedURL = daemonBundleURL.appendingPathComponent(relativePath, isDirectory: true)
        guard fileManager.fileExists(atPath: nestedURL.path),
              let daemonInfo = infoDictionary(at: daemonBundleURL.appendingPathComponent("Contents/Info.plist")),
              let nestedInfo = infoDictionary(at: nestedURL.appendingPathComponent("Contents/Info.plist")),
              daemonInfo["CFBundleIdentifier"] as? String == axonDaemonIdentifier,
              nestedInfo["CFBundleIdentifier"] as? String == identifier,
              let daemonVersion = daemonInfo["CFBundleShortVersionString"] as? String,
              !daemonVersion.isEmpty,
              nestedInfo["CFBundleShortVersionString"] as? String == daemonVersion,
              let executable = nestedInfo["CFBundleExecutable"] as? String,
              isExecutableRegularFile(
                  atPath: nestedURL.appendingPathComponent("Contents/MacOS/\(executable)").path,
                  fileManager: fileManager
              )
        else {
            return nil
        }
        return nestedURL
    }

    /// Returns the CLI of the daemon bundle that encloses a nested editor.
    ///
    /// The editor's only reliable route to a matching CLI is the bundle it was shipped inside. It
    /// cannot ask Launch Services, which happily answers with whichever Axon it saw most recently,
    /// and it cannot look for a sibling, which is the pre-nesting layout. Identity is checked on
    /// the enclosing bundle for the same reason `DaemonProgram.resolved` checks it: any consumer
    /// may embed the editor, and that layout is indistinguishable from Axon's own by shape alone.
    public static func pairedDaemonCLIURL(
        from editorBundleURL: URL,
        fileManager: FileManager = .default
    ) -> URL? {
        guard let daemonBundleURL = enclosingApp(ofNested: editorBundleURL),
              let bundle = AppBundle(bundleURL: daemonBundleURL, fileManager: fileManager),
              bundle.identifier == axonDaemonIdentifier
        else {
            return nil
        }
        let cliURL = daemonBundleURL.appendingPathComponent(bundledCLIRelativePath)
        guard isExecutableRegularFile(atPath: cliURL.path, fileManager: fileManager) else {
            return nil
        }
        return cliURL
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
