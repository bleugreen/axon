import AxonClient
import Darwin
import Foundation

// The part of `axon` that installs and supervises Axon's launchd jobs. The Rust CLI at
// Contents/Resources/bin/axon is the command people run; it execs this for the verbs below, with the
// same arguments, so messages here speak as `axon`.

let arguments = Array(CommandLine.arguments.dropFirst())
let command = arguments.first ?? "bootstrap"
let socketPath = AxonEnvironment.socketPath()

do {
    switch command {
    case "start":
        try startAxon()

    case "bootstrap", "setup":
        try runSetup()

    case "daemon":
        try handleDaemonCommand(arguments: arguments)

    default:
        throw CLIError.missingArguments("unknown command: \(command)")
    }
} catch let error as CLIError {
    fputs("axon: \(error)\n", stderr)
    exit(error.exitCode)
} catch {
    fputs("axon: \(error)\n", stderr)
    exit(1)
}

private func runSetup() throws {
    try startAxon()
    let report = try? waitForDaemonReport(timeoutSeconds: 5)
    if report?.permissions.first(where: { $0.name == HealthPermission.accessibility })?.granted != true {
        _ = try SocketClient(path: socketPath)
            .send(JSONRPCRequest(id: .string("permit"), method: "permit"))
    }
    printSetupStatus()
}

private func printSetupStatus() {
    // Any answer but an error is a running daemon; only one of this version describes its grants.
    let answer = try? SocketClient(path: socketPath, responseTimeoutSeconds: 10)
        .send(JSONRPCRequest(id: .string("health"), method: "health"))
    let running = answer != nil && answer?.error == nil
    let report = answer?.result.flatMap { try? DaemonReport(jsonObject: $0) }
    let accessible = report?.permissions.first { $0.name == HealthPermission.accessibility }?.granted == true
    print("Daemon: \(running ? "running" : "not running")")
    print("Socket: \(socketPath)")
    print("Accessibility: \(accessible ? "granted" : "not granted")")
    if accessible {
        print("")
        print("Register with an MCP client:")
        print("  claude mcp add axon -- axon mcp")
        print("  codex mcp add axon -- axon mcp")
    }
}

/// Brings this install up through launchd, registering it first when it has to.
///
/// This is what opening Axon.app runs: the bundle's main executable is the daemon, and an
/// unsupervised open of it calls `start` here and exits. So `start` never opens the outer bundle,
/// which would call back into itself. What it does depends on what is registered (`StartPlan`):
/// nothing, or an incomplete or stale registration of this copy, installs both jobs; a complete one
/// loads whatever is not loaded and starts the menu, which is how a quit menu comes back; another
/// copy's registration is left alone, its menu started, and the way to switch printed.
private func startAxon() throws {
    let bundle = axonBundle()
    let supervision = Supervision.registered(socketPath: socketPath)
    // A bundled CLI decides against its own copy's programs, so a menu registered from another
    // copy reads as incomplete; the registered view would compare that plist with itself.
    let plan = bundle == nil
        ? supervision.startPlan(mainExecutable: nil)
        : try bundledSupervision().startPlan(mainExecutable: bundle?.mainExecutablePath)
    switch plan {
    case .install:
        // Opening a quarantined copy runs it from an App Translocation mount under /var/folders,
        // which disappears; registering that would leave a login item pointing at nothing.
        if let main = bundle?.mainExecutablePath, DaemonRegistrationPath.ephemeralWarning(for: main) != nil {
            throw CLIError.operationFailed(
                "Axon is running from a temporary location (\(main)). Move Axon.app to Applications, then open it again."
            )
        }
        try installDaemon()
    case .resume:
        try bundledSupervision().resume()
        print("Axon is running from \(bundle?.path ?? "this install")")
    case let .elsewhere(registeredPath):
        try supervision.startRegisteredMenu()
        print("Axon is registered from \(registeredPath), which keeps running.")
        if let bundle {
            print("This copy (\(bundle.path)) is not the registered one. To switch to it, choose Use This Copy in its menu, or run:")
            print("  \(URL(fileURLWithPath: bundle.path).appendingPathComponent(AppBundle.bundledCLIRelativePath).path) daemon install")
        }
    case .nothingRegistered:
        throw CLIError.operationFailed(
            "No Axon is registered. Open Axon.app, or run its Contents/Resources/bin/axon daemon install."
        )
    }
}

/// The Axon.app this CLI is inside, when it is inside Axon's own bundle.
private func axonBundle() -> AppBundle? {
    guard let executable = try? resolvedExecutablePath(),
          let bundle = AppBundle.enclosing(executable),
          bundle.identifier == AppBundle.axonDaemonIdentifier,
          bundle.mainExecutablePath != nil
    else {
        return nil
    }
    return bundle
}

/// The CLI-managed embedding lifecycle: two LaunchAgents, the daemon and its menu, both pointing
/// inside the invoking Axon.app.
///
/// There is one registration truth. Earlier versions copied the binary into an Application Support
/// bundle and registered the copy, which meant the path a consumer installed and the path macOS
/// launched could drift apart, and an upgrade in place left the old copy running. The agents now
/// point inside the invoking install, which is why callers must invoke it from a permanent path.
private func handleDaemonCommand(arguments: [String]) throws {
    guard let subcommand = arguments.dropFirst().first else {
        throw CLIError.missingArguments("daemon requires install, uninstall, or restart")
    }
    switch subcommand {
    case "install":
        try installDaemon()
    case "restart":
        // Restart deliberately does not re-register. It restarts the jobs that are installed,
        // whatever binary is asking, so restarting from a build directory cannot repoint a
        // working installation at a path that is about to disappear.
        let supervision = Supervision.registered(socketPath: socketPath)
        let registered = supervision.daemon.configuration.program.executablePath
        let report = try supervision.restart(waitUntilReady: { try waitForDaemonReport(from: registered) })
        print("restarted \(LaunchAgentConfiguration.daemonLabel) -> \(registered)")
        if supervision.menu.plistExists {
            print("restarted \(LaunchAgentConfiguration.menuLabel) -> \(supervision.menu.configuration.program.executablePath)")
        }
        print("daemon ready (pid \(report.processId), version \(report.version))")
    case "uninstall":
        try Supervision.registered(socketPath: socketPath).uninstall()
        print("unregistered \(LaunchAgentConfiguration.menuLabel) and \(LaunchAgentConfiguration.daemonLabel)")
    default:
        throw CLIError.missingArguments("daemon requires install, uninstall, or restart")
    }
}

/// The two jobs for the Axon.app this CLI is inside.
private func bundledSupervision() throws -> Supervision {
    let invoked = try resolvedExecutablePath()
    let program = DaemonProgram.resolved(invokedExecutable: invoked)
    guard case .appBundle = program.identity, let bundle = AppBundle.enclosing(program.executablePath) else {
        throw SupervisionError.unbundled(cliPath: invoked)
    }
    return Supervision.bundled(
        program: program,
        bundlePath: bundle.path,
        socketPath: socketPath,
        environment: ProcessInfo.processInfo.environment
    )
}

/// `daemon install`: the shell-v2 finisher, and what `start` runs when this copy is not
/// registered completely.
private func installDaemon() throws {
    let supervision = try bundledSupervision()
    let program = supervision.daemon.configuration.program
    warnAboutEphemeralInstall(program.executablePath)
    try stopUnsupervisedDaemon(supervision)
    // Strict for install: the program being registered is this release's daemon, which always says
    // where it runs, and the answer must come from the process launchd just started. A daemon
    // nothing supervises that still holds the socket cannot pass for it.
    let report = try supervision.install(waitUntilReady: {
        try waitForDaemonReport(from: program.executablePath, launchdJob: supervision.daemon)
    })
    print("registered \(supervision.daemon.configuration.label) -> \(program.executablePath)")
    // Which of the two TCC rules this registration follows is the thing a consumer cannot see
    // from the path alone, and it decides whether the next upgrade needs a human in
    // System Settings.
    print("identity: \(program.identityDescription)")
    print("registered \(supervision.menu.configuration.label) -> \(supervision.menu.configuration.program.executablePath)")
    print("daemon ready (pid \(report.processId), version \(report.version))")
    removeRetiredCredentialIndex()
    // Only once this install is proven to answer. Both entry points reach here — the installer
    // script and the in-app update finisher both run `daemon install` — so neither has to carry
    // its own cleanup.
    pruneSupersededInstalls(program: program, registrationPath: supervision.daemon.registration().path)
    LaunchAgentManager.retireUpdateFinisher(ownedBy: getpid())
}

/// Stops a daemon that answers the socket from outside launchd, before anything is written.
///
/// Such a daemon is an earlier Axon that was opened rather than registered, or the 0.3.x app that
/// ran this install as its update finisher and never quit. It holds the socket lock, so the daemon
/// about to be registered could never serve. A rollback cannot bring it back once stopped, which is
/// acceptable: its bundle is the one being replaced.
private func stopUnsupervisedDaemon(_ supervision: Supervision) throws {
    let answering = try? SocketClient(path: socketPath, responseTimeoutSeconds: 2)
        .send(JSONRPCRequest(id: .string("health"), method: "health"))
    let report = answering?.result.flatMap { try? DaemonReport(jsonObject: $0) }
    let launchdPid = Supervision.registered(socketPath: socketPath).daemon.jobState().processId
    guard let incumbent = Supervision.unsupervisedIncumbent(answering: report, launchdPid: launchdPid) else {
        return
    }
    _ = try? SocketClient(path: socketPath, responseTimeoutSeconds: 2)
        .send(JSONRPCRequest(id: .string("shutdown"), method: "shutdown"))
    guard waitUntilDaemonStops(timeoutSeconds: 10) else {
        throw CLIError.operationFailed("""
        Axon \(incumbent.version) (pid \(incumbent.processId)) is running outside launchd and did not stop. \
        Quit it from its menu bar item, then run this again.
        """)
    }
    print("stopped Axon \(incumbent.version) (pid \(incumbent.processId)), which was running outside launchd")
}

/// Deletes the 1Password active-credential index an earlier release left behind.
///
/// It is HMAC digests of secret values and nothing reads it since 0.4.0. The Keychain key that made
/// it meaningful is deliberately left alone: deleting another binary's Keychain item can raise a
/// prompt, which would break a zero-prompt upgrade, so docs/install.md gives the command instead.
private func removeRetiredCredentialIndex() {
    let index = AxonEnvironment.retiredActiveCredentialIndexURL()
    guard FileManager.default.fileExists(atPath: index.path) else { return }
    do {
        try FileManager.default.removeItem(at: index)
        print("removed the retired 1Password active-credential index at \(index.path)")
    } catch {
        print("could not remove the retired active-credential index at \(index.path): \(error)")
    }
}

/// Removes install directories this install superseded, once it is serving.
///
/// Applies only to the versioned layout `install.sh` writes, which is the one that accumulates: a
/// bundle at a fixed location is replaced in place and has nothing to leave behind. Failures are
/// reported and never fatal — an install that works must not be undone by a cleanup that does not.
private func pruneSupersededInstalls(program: DaemonProgram, registrationPath: String?) {
    guard let bundle = AppBundle.enclosing(program.executablePath) else {
        return
    }
    let bundleURL = URL(fileURLWithPath: bundle.path, isDirectory: true)
    guard case let .versioned(root, _) = InstallLayout.detect(bundleURL: bundleURL) else {
        return
    }
    let protectedPaths = [bundleURL.path] + (registrationPath.map { [$0] } ?? [])
    for directory in InstallPruning.superseded(root: root, protecting: protectedPaths) {
        do {
            try FileManager.default.removeItem(at: directory)
            print("pruned superseded install \(directory.path)")
        } catch {
            print("could not prune \(directory.path): \(error)")
        }
    }
}

private func warnAboutEphemeralInstall(_ path: String) {
    guard let warning = DaemonRegistrationPath.ephemeralWarning(for: path) else {
        return
    }
    fputs("axon: warning: \(warning)\n", stderr)
}

/// The real path of the running executable, with every symlink resolved.
///
/// Resolution matters because the Homebrew cask installs `axon` as a symlink into the app bundle.
/// This path is what `daemon install` registers with launchd and what callers walk to find the
/// enclosing `.app`; an unresolved link breaks both.
private func resolvedExecutablePath() throws -> String {
    let rawPath = CommandLine.arguments[0]
    let candidate: String
    if rawPath.hasPrefix("/") {
        candidate = rawPath
    } else if !rawPath.contains("/"), let pathExecutable = executablePathFromPATH(rawPath) {
        candidate = pathExecutable
    } else {
        let currentDirectory = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
        candidate = currentDirectory.appendingPathComponent(rawPath).standardizedFileURL.path
    }
    return URL(fileURLWithPath: candidate).resolvingSymlinksInPath().path
}

private func executablePathFromPATH(_ executableName: String) -> String? {
    let fileManager = FileManager.default
    let pathDirectories = ProcessInfo.processInfo.environment["PATH"]?.split(separator: ":").map(String.init) ?? []
    for directory in pathDirectories {
        let candidate = URL(fileURLWithPath: directory).appendingPathComponent(executableName).path
        if fileManager.isExecutableFile(atPath: candidate) {
            return candidate
        }
    }
    return nil
}

/// Waits until the daemon answers a health request.
///
/// A successful round trip is the readiness contract: the socket existing proves only that some
/// process bound it, which is exactly the state a half-started daemon leaves behind. With a
/// `program`, the answer must also come from it, so a daemon nothing supervises that still holds
/// the socket cannot pass for the one just registered.
///
/// With a `launchdJob`, the answer must also carry provenance and come from that job's process.
private func waitForDaemonReport(
    from program: String? = nil,
    launchdJob: LaunchAgentManager? = nil,
    timeoutSeconds: TimeInterval = 30
) throws -> DaemonReport {
    let deadline = Date().addingTimeInterval(timeoutSeconds)
    var lastError: Error = SocketError.connectionClosed

    while Date() < deadline {
        do {
            let response = try SocketClient(path: socketPath, responseTimeoutSeconds: 2)
                .send(JSONRPCRequest(id: .string("health"), method: "health"))
            if let error = response.error {
                throw CLIError.operationFailed(error.message)
            }
            let report = try DaemonReport(jsonObject: response.result ?? [:])
            if let program, !Supervision.report(report, isFrom: program) {
                throw CLIError.operationFailed(
                    "the daemon answering is \(report.provenance?.executablePath ?? "unknown") (pid \(report.processId)), not \(program)"
                )
            }
            if let launchdJob {
                let launchdPid = launchdJob.jobState().processId
                guard report.provenance != nil, launchdPid == report.processId else {
                    throw CLIError.operationFailed(
                        "the daemon answering (pid \(report.processId)) is not \(launchdJob.configuration.label) (pid \(launchdPid.map(String.init) ?? "none"))"
                    )
                }
            }
            return report
        } catch {
            lastError = error
            Thread.sleep(forTimeInterval: 0.05)
        }
    }

    throw CLIError.operationFailed("daemon did not become ready at \(socketPath): \(lastError)")
}

private func waitUntilDaemonStops(timeoutSeconds: TimeInterval) -> Bool {
    let deadline = Date().addingTimeInterval(timeoutSeconds)
    while Date() < deadline {
        let reachable = (try? SocketClient(path: socketPath, responseTimeoutSeconds: 1)
            .send(JSONRPCRequest(id: .string("health"), method: "health"))) != nil
        if !reachable {
            return true
        }
        Thread.sleep(forTimeInterval: 0.05)
    }
    return false
}
