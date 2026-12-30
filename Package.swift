// swift-tools-version: 6.2

import PackageDescription

let package = Package(
    name: "axon",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "AxonMenuApp", targets: ["AxonMenuApp"])
    ],
    targets: [
        // What the menu needs in-process: the daemon's socket client, the health and contract models,
        // and bundle lookup. Nothing here may call a privacy-gated API; `PrivacyBoundaryTests`
        // enforces it.
        .target(
            name: "AxonClient"
        ),
        // The menu shell. It depends on AxonClient alone, so nothing that calls a privacy-gated API
        // is reachable from it; the daemon does that work under its own identity.
        .executableTarget(
            name: "AxonMenuApp",
            dependencies: ["AxonClient"]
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
