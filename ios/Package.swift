// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "RemoteKit",
    platforms: [.macOS(.v14), .iOS(.v17)],
    products: [.library(name: "RemoteKit", targets: ["RemoteKit"])],
    targets: [
        // Made by `./build.sh library` from rust/crates/okp-pairing.
        .binaryTarget(name: "OkpPairing", path: "Generated/OkpPairing.xcframework"),
        .target(name: "RemoteKit", dependencies: ["OkpPairing"], path: "RemoteKit"),
        .testTarget(name: "RemoteKitTests", dependencies: ["RemoteKit", "OkpPairing"], path: "Tests"),
    ]
)
