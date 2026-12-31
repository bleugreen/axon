import Foundation

/// The parts of Axon's bundle layout the menu needs to find its way around.
///
/// Axon ships one bundle. It holds the Rust daemon at `Contents/MacOS/Axon`, the Rust CLI at
/// `Contents/Resources/bin/axon`, and one nested app, the menu bar shell at
/// `Contents/Library/Applications/Axon Menu.app`.
///
/// `Contents/Library/Applications` is the location macOS reserves for a nested application, and nesting
/// is what makes the pair inseparable: one bundle to drag, one bundle to replace. The menu is not in
/// `Contents/MacOS` because a second executable there becomes a privacy subject keyed by its path,
/// while a nested application is its own subject, which lets the shell hold no grant at all.
public enum AppBundle {
    /// The relative path of the CLI inside the outer bundle.
    public static let bundledCLIRelativePath = "Contents/Resources/bin/axon"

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

    /// `CFBundleShortVersionString` of the bundle at `bundleURL`, when it declares one.
    public static func shortVersion(of bundleURL: URL) -> String? {
        guard
            let data = try? Data(contentsOf: bundleURL.appendingPathComponent("Contents/Info.plist")),
            let plist = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil)
        else {
            return nil
        }
        return (plist as? [String: Any])?["CFBundleShortVersionString"] as? String
    }
}
