/// Which mechanism installs an update over the enclosing `Axon.app`.
enum UpdateRoute: Equatable, Sendable {
    /// Homebrew owns the enclosing bundle, so `brew upgrade` replaces it.
    case homebrew
    /// Axon downloads, verifies, and replaces the enclosing bundle itself.
    case direct

    /// The route the user confirmed, provided it still holds once they have; nil when they decline.
    ///
    /// A cask can be installed or removed while the dialog is open, so the route is resolved again
    /// after each confirmation, and a changed route is put to the user rather than run.
    @MainActor
    static func confirmed(
        resolve: @MainActor () async -> UpdateRoute,
        confirm: @MainActor (UpdateRoute) -> Bool
    ) async -> UpdateRoute? {
        var route = await resolve()
        while confirm(route) {
            let current = await resolve()
            if current == route { return route }
            route = current
        }
        return nil
    }
}
