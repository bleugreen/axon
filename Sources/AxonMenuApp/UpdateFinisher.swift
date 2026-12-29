import AxonClient
import Foundation

/// The update finisher the shell arms, for every path that re-registers from a bundle.
enum UpdateFinisher {
    /// `<bundle>/Contents/Resources/bin/axon daemon install`, as shell-v1 fixes it.
    static func configuration(enclosingBundle: URL, socketPath: String) -> LaunchAgentConfiguration {
        LaunchAgentConfiguration.updateFinisher(
            cliPath: enclosingBundle.appendingPathComponent(AppBundle.bundledCLIRelativePath).path,
            socketPath: socketPath
        )
    }

    static func arm(enclosingBundle: URL, socketPath: String) throws {
        try LaunchAgentManager(configuration: configuration(enclosingBundle: enclosingBundle, socketPath: socketPath)).start()
    }
}
