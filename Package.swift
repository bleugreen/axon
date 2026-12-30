// swift-tools-version: 6.2

import PackageDescription

let package = Package(
    name: "axon",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "axon-lifecycle", targets: ["AxonLifecycle"]),
        .executable(name: "AxonMenuApp", targets: ["AxonMenuApp"]),
        .library(name: "AxonClient", targets: ["AxonClient"])
    ],
    targets: [
        // The unprivileged half of Axon: the socket client, health and contract models, bundle and
        // launchd plumbing, and the updater. Nothing here may call a privacy-gated API, because the
        // menu shell links only this; `PrivacyBoundaryTests` enforces it.
        .target(
            name: "AxonClient"
        ),
        // What the Rust `axon` (rust/axon-cli) execs to install and supervise the launchd jobs.
        .executableTarget(
            name: "AxonLifecycle",
            dependencies: ["AxonClient"]
        ),
        // The menu shell. It depends on AxonClient alone, so nothing that calls a privacy-gated API
        // is reachable from it; the daemon does that work under its own identity.
        .executableTarget(
            name: "AxonMenuApp",
            dependencies: ["AxonClient"]
        ),
        .executableTarget(
            name: "AxonReorderFixtureApp"
        ),
        .testTarget(
            name: "AxonClientTests",
            dependencies: ["AxonClient"]
        ),
        .testTarget(
            name: "AxonMenuAppTests",
            dependencies: ["AxonClient", "AxonMenuApp"]
        )
    ]
)
