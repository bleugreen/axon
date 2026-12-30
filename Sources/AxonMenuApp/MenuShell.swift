import AppKit
import AxonClient
import Darwin
import Foundation

/// The Axon menu bar item: a presentation of the daemon, holding no privacy grant of its own.
///
/// Everything it shows comes from the daemon over the socket (shell-v2, `ShellContract`), and
/// everything it does that needs a grant (the Accessibility prompt, Automation consent) is a request
/// the daemon carries out under its own identity. What is left here needs none: menus and alerts,
/// reading bundle Info.plists, asking the bundled CLI about the registration, and the updater.
@MainActor
final class MenuShell: NSObject, NSApplicationDelegate, NSMenuDelegate {
    nonisolated private static let homebrewCaskName = "axon"

    private let socketPath = AxonEnvironment.socketPath()
    private lazy var client = DaemonClient(socketPath: socketPath)
    private lazy var statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private let enclosingBundle = AppBundle.enclosingApp(ofNested: Bundle.main.bundleURL)
    private let updateChecker = ReleaseUpdateChecker()
    private let homebrewInstaller: HomebrewInstaller? = HomebrewInstaller.locate().map { HomebrewInstaller(brewURL: $0) }
    /// Resolving the route suspends, so a second click could otherwise start a second update.
    private var isConfirmingUpdate = false
    private var inputs: MenuInputs
    private var pollInFlight = false
    private var registrationReadInFlight = false
    private var pollTimer: Timer?
    private weak var openMenu: NSMenu?

    override init() {
        let enclosing = AppBundle.enclosingApp(ofNested: Bundle.main.bundleURL)
        inputs = MenuInputs(
            enclosingBundlePath: enclosing?.path,
            shellVersion: enclosing.flatMap(AppBundle.shortVersion(of:))
                ?? AppBundle.shortVersion(of: Bundle.main.bundleURL)
                ?? AxonVersion.current,
            socketPath: AxonEnvironment.socketPath()
        )
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        UserDefaults.standard.set(false, forKey: "NSQuitAlwaysKeepsWindows")
        configureStatusButton()
        // Whatever started this copy, an update's scaffolding is the successor's to clear. A menu
        // on a private socket (a bench or qualification candidate) leaves the production
        // updater's label alone.
        if !servesPrivateSocket {
            UpdateFinisher.reap()
        }
        render()
        readRegistration()
        poll()
        pollTimer = Timer.scheduledTimer(withTimeInterval: ShellContract.Timeout.poll, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.poll() }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        pollTimer?.invalidate()
    }

    // MARK: - Polling

    /// `health`, off the main thread, one round at a time. A round that times out keeps what the
    /// shell last knew rather than replacing it with a guess.
    private func poll() {
        guard !pollInFlight else { return }
        pollInFlight = true
        let client = client
        Task.detached(priority: .utility) {
            let health = Result { try client.health() }
            await MainActor.run { [weak self] in
                self?.apply(health: health)
            }
        }
    }

    private func apply(health: Result<DaemonReport, Error>) {
        pollInFlight = false
        switch health {
        case let .success(report):
            inputs.daemon = .answered(report, stale: false)
            inputs.daemonExecutablePath = report.provenance?.executablePath ?? Self.executablePath(ofProcess: report.processId)
        case let .failure(error):
            switch (error as? DaemonCallError, inputs.daemon) {
            case (.notRunning?, _):
                inputs.daemon = .notRunning(socketPath: socketPath)
                inputs.daemonExecutablePath = nil
            case let (.unreadable(_, reason)?, _):
                inputs.daemon = .unreadable(reason)
            case let (_, .answered(report, _)):
                inputs.daemon = .answered(report, stale: true)
            default:
                inputs.daemon = .unreachable(String(describing: error))
            }
        }
        render()
    }

    /// The executable behind a pid, for a daemon whose health does not say where it lives.
    private static func executablePath(ofProcess processId: Int) -> String? {
        var buffer = [CChar](repeating: 0, count: 4096)
        let length = proc_pidpath(Int32(processId), &buffer, UInt32(buffer.count))
        guard length > 0 else {
            return nil
        }
        return String(decoding: buffer.prefix(Int(length)).map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }

    // MARK: - Rendering

    private func render() {
        let menu = NSMenu()
        menu.delegate = self
        populate(menu)
        statusItem.menu = menu
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        populate(menu)
    }

    /// Whether Browser Automation is offered is asked of the daemon only when a person opens the
    /// menu, so no Automation determination happens earlier than their own use of Axon. The menu
    /// opens with the last answer and is rebuilt in place when the new one arrives.
    func menuWillOpen(_ menu: NSMenu) {
        openMenu = menu
        readRegistration()
        guard case .compatible = MenuModel.standing(inputs) else { return }
        let client = client
        Task.detached(priority: .userInitiated) {
            let status = try? client.automationStatus()
            await MainActor.run { [weak self] in
                guard let self, let status, status.need != self.inputs.consentNeed else { return }
                self.inputs.consentNeed = status.need
                if let open = self.openMenu {
                    self.menuNeedsUpdate(open)
                }
            }
        }
    }

    func menuDidClose(_ menu: NSMenu) {
        openMenu = nil
    }

    private func populate(_ menu: NSMenu) {
        for entry in MenuModel.entries(inputs) {
            switch entry {
            case let .label(title):
                let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
                item.isEnabled = false
                menu.addItem(item)
            case let .action(title, action, enabled, key):
                let item = ActionItem(title: title, action: #selector(chooseMenuAction(_:)), keyEquivalent: key)
                item.menuAction = action
                item.target = self
                item.isEnabled = enabled
                menu.addItem(item)
            case .separator:
                menu.addItem(.separator())
            }
        }
        menu.autoenablesItems = false
    }

    @objc private func chooseMenuAction(_ sender: ActionItem) {
        guard let action = sender.menuAction else { return }
        switch action {
        case .useThisCopy: useThisCopy()
        case .requestAccessibility: requestAccessibility()
        case .browserAutomation: requestBrowserAutomation()
        case .checkForUpdates: checkForUpdates()
        case .performUpdate: performAvailableUpdate()
        case .openReleasePage: openReleasePage()
        case .quit: NSApp.terminate(nil)
        }
    }

    /// The icon, or the name when the bundle has lost its image: without either, the item would be
    /// an invisible gap in the menu bar.
    private func configureStatusButton() {
        guard let button = statusItem.button else { return }
        button.toolTip = "Axon"
        guard let image = NSImage(named: "AxonMenuBarTemplate") else {
            button.title = "Axon"
            return
        }
        image.size = NSSize(width: 22, height: 22)
        image.isTemplate = true
        button.image = image
        button.imagePosition = .imageOnly
    }

    // MARK: - Permissions

    private func requestAccessibility() {
        let client = client
        Task.detached(priority: .userInitiated) {
            let result = Result { try client.permit() }
            await MainActor.run { [weak self] in
                if case let .failure(error) = result {
                    self?.showAlert(title: "Could Not Request Accessibility", message: String(describing: error))
                }
                self?.poll()
            }
        }
    }

    /// Asks the daemon to request Automation consent for the running browsers. The daemon presents
    /// the dialog, so the grant is minted for the daemon's identity; this process only waits.
    private func requestBrowserAutomation() {
        let client = client
        Task.detached(priority: .userInitiated) {
            let result = Result { try client.requestAutomation() }
            await MainActor.run { [weak self] in self?.presentConsent(result) }
        }
    }

    private func presentConsent(_ result: Result<AutomationRequestReport, Error>) {
        switch result {
        case let .success(report):
            inputs.consentNeed = report.need
            render()
            guard !report.outcomes.isEmpty else {
                showAlert(
                    title: "No Supported Browser Running",
                    message: "macOS can only grant control of a browser that is running. Open Safari or Google Chrome, then choose Browser Automation... again."
                )
                return
            }
            let lines = report.outcomes.map { outcome in
                outcome.granted ? "\(outcome.app): allowed" : "\(outcome.app): \(outcome.detail ?? "not granted")"
            }
            showAlert(title: "Browser Automation", message: lines.joined(separator: "\n\n"))
        case let .failure(error):
            if (error as? DaemonCallError)?.refusal == .consentInProgress {
                showAlert(title: "Browser Automation", message: "A consent dialog is already open. Answer it, then choose Browser Automation... again if anything is left.")
            } else {
                showAlert(title: "Browser Automation", message: String(describing: error))
            }
        }
    }

    // MARK: - Registration

    /// Asks the bundled CLI where the login item points, as the menu starts and each time it opens.
    /// Not with every poll: that would start a process every two seconds to read what an install
    /// changes. An open menu is rebuilt in place if the answer differs.
    private func readRegistration() {
        guard let enclosingBundle, !registrationReadInFlight else { return }
        registrationReadInFlight = true
        let cli = enclosingBundle.appendingPathComponent(AppBundle.bundledCLIRelativePath)
        Task.detached(priority: .utility) {
            let read = Result { try RegistrationReader.registeredPath(askedOf: cli) }
            await MainActor.run { [weak self] in
                self?.apply(registeredPath: read, enclosingBundle: enclosingBundle)
            }
        }
    }

    private func apply(registeredPath: Result<String?, Error>, enclosingBundle: URL) {
        registrationReadInFlight = false
        var warning: String?
        switch registeredPath {
        case let .success(path):
            warning = RegistrationReader.warning(registeredPath: path, enclosingBundle: enclosingBundle)
        case let .failure(error):
            // The menu says nothing it does not know; menu.err.log says why.
            FileHandle.standardError.write(Data("could not read the registration: \(error)\n".utf8))
        }
        guard warning != inputs.registrationWarning else { return }
        inputs.registrationWarning = warning
        if let openMenu {
            menuNeedsUpdate(openMenu)
        }
    }

    /// Whether this menu presents a daemon on a socket other than the production one, as a bench or
    /// qualification candidate does. Registration and update scaffolding belong to production.
    private var servesPrivateSocket: Bool {
        socketPath != AxonEnvironment.defaultSocketPath
    }

    /// Makes the enclosing bundle the registered one, through the same finisher an update uses,
    /// then quits: launchd owns the registration now, and it points here.
    private func useThisCopy() {
        guard !servesPrivateSocket else {
            showAlert(
                title: "Cannot Use This Copy",
                message: "This menu presents a private daemon at \(socketPath). Use This Copy registers the login items on \(AxonEnvironment.defaultSocketPath), so it is only offered there."
            )
            return
        }
        guard let enclosingBundle else {
            showAlert(title: "Cannot Use This Copy", message: "This menu is not inside an Axon.app, so there is no bundle to register.")
            return
        }
        let cli = enclosingBundle.appendingPathComponent(AppBundle.bundledCLIRelativePath)
        guard AppBundle.isExecutableRegularFile(atPath: cli.path) else {
            showAlert(title: "Cannot Use This Copy", message: "This bundle has no CLI at \(cli.path), so it cannot register itself.")
            return
        }
        do {
            try UpdateFinisher.arm(enclosingBundle: enclosingBundle, socketPath: socketPath)
        } catch {
            showAlert(title: "Cannot Use This Copy", message: String(describing: error))
            return
        }
        NSApp.terminate(nil)
    }

    // MARK: - Updates

    private func setUpdate(_ state: UpdateState) {
        inputs.update = state
        render()
    }

    private func checkForUpdates() {
        setUpdate(.checking)
        let current = inputs.shellVersion
        Task { @MainActor in
            do {
                let update = try await updateChecker.check(currentVersion: current)
                if update.isUpdateAvailable {
                    setUpdate(.available(update))
                } else {
                    setUpdate(.upToDate(version: update.currentVersion))
                }
            } catch {
                setUpdate(.failed(reason: String(describing: error), update: nil))
            }
        }
    }

    private func openReleasePage() {
        guard case let .failed(_, update) = inputs.update, let update else { return }
        NSWorkspace.shared.open(update.releaseURL)
    }

    /// Installs the available update over the enclosing `Axon.app` (never this nested bundle), by
    /// whichever mechanism owns the install, then hands re-registration to launchd. Nothing here
    /// terminates this process: the finisher's `daemon install` re-registers the jobs, and that is
    /// what retires this copy.
    private func performAvailableUpdate() {
        guard case let .available(update) = inputs.update, !isConfirmingUpdate else { return }
        guard let enclosingBundle else {
            showAlert(title: "Update Unavailable", message: "This menu is not inside an Axon.app, so there is nothing for it to update.")
            return
        }
        isConfirmingUpdate = true
        Task { @MainActor in
            defer { isConfirmingUpdate = false }
            let route = await UpdateRoute.confirmed(
                resolve: { await self.resolveUpdateRoute(for: enclosingBundle) },
                confirm: { self.confirmUpdate(update, replacing: enclosingBundle, by: $0) }
            )
            guard let route else { return }
            install(update, replacing: enclosingBundle, by: route)
        }
    }

    private func resolveUpdateRoute(for enclosingBundle: URL) async -> UpdateRoute {
        guard let installer = homebrewInstaller else { return .direct }
        return await Task.detached(priority: .userInitiated) {
            let owned = (try? installer.caskOwns(bundle: enclosingBundle, cask: Self.homebrewCaskName)) ?? false
            return owned ? .homebrew : .direct
        }.value
    }

    private func confirmUpdate(_ update: ReleaseUpdate, replacing enclosingBundle: URL, by route: UpdateRoute) -> Bool {
        let alert = NSAlert()
        alert.messageText = "Update Axon to \(update.latestVersion)?"
        switch route {
        case .homebrew:
            alert.informativeText = "Axon will install the update via Homebrew and restart."
        case .direct:
            alert.informativeText = "Axon will download \(update.latestVersion), verify its checksum and signature, replace \(enclosingBundle.path), and restart. Your permissions are kept."
        }
        alert.addButton(withTitle: "Update")
        alert.addButton(withTitle: "Cancel")
        NSApp.activate()
        return alert.runModal() == .alertFirstButtonReturn
    }

    private func install(_ update: ReleaseUpdate, replacing enclosingBundle: URL, by route: UpdateRoute) {
        let socketPath = socketPath
        if route == .homebrew, let installer = homebrewInstaller {
            setUpdate(.installing(version: update.latestVersion))
            Task.detached(priority: .userInitiated) {
                let outcome = Result {
                    try installer.upgradeCask(
                        name: Self.homebrewCaskName,
                        bundle: enclosingBundle,
                        to: update.latestVersion
                    )
                    // The cask re-registers nothing on upgrade, so the finisher does it, from the
                    // bundle Homebrew just replaced in place.
                    try UpdateFinisher.arm(enclosingBundle: enclosingBundle, socketPath: socketPath)
                }
                await MainActor.run { [weak self] in
                    switch outcome {
                    case .success:
                        self?.setUpdate(.restarting(version: update.latestVersion))
                    case let .failure(error):
                        self?.setUpdate(.available(update))
                        self?.showAlert(title: "Update Failed", message: String(describing: error))
                    }
                }
            }
            return
        }

        setUpdate(.downloading(version: update.latestVersion, progress: 0))
        let version = update.latestVersion
        Task { @MainActor in
            do {
                let installed = try await ReleaseInstaller().install(update: update, replacing: enclosingBundle) { fraction in
                    Task { @MainActor [weak self] in
                        guard let self, case .downloading = self.inputs.update else { return }
                        self.setUpdate(.downloading(version: version, progress: min(max(fraction, 0), 1)))
                    }
                }
                setUpdate(.installing(version: installed.version))
                try UpdateFinisher.arm(enclosingBundle: installed.bundleURL, socketPath: socketPath)
                setUpdate(.restarting(version: installed.version))
            } catch {
                let reason = String(describing: error)
                setUpdate(.failed(reason: reason, update: update))
                showAlert(title: "Update Failed", message: reason)
            }
        }
    }

    private func showAlert(title: String, message: String) {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = message
        alert.addButton(withTitle: "OK")
        NSApp.activate()
        alert.runModal()
    }
}

/// A menu item that carries the model's action, so one selector serves every entry.
private final class ActionItem: NSMenuItem {
    var menuAction: MenuAction?
}

@main
enum AxonMenuMain {
    static func main() {
        // One menu per user. launchd starts one, and Spotlight or Finder can open the nested
        // bundle again; the later copy leaves, exiting 0 so launchd does not count it as a crash.
        if let identifier = Bundle.main.bundleIdentifier,
           NSRunningApplication.runningApplications(withBundleIdentifier: identifier)
               .contains(where: { $0.processIdentifier != ProcessInfo.processInfo.processIdentifier }) {
            exit(0)
        }
        MainActor.assumeIsolated {
            let app = NSApplication.shared
            let shell = MenuShell()
            app.delegate = shell
            withExtendedLifetime(shell) { app.run() }
        }
    }
}
