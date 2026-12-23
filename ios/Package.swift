// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "RemoteKit",
    platforms: [.macOS(.v14), .iOS(.v17)],
    products: [.library(name: "RemoteKit", targets: ["RemoteKit"])],
    targets: [
        .target(name: "RemoteKit", path: "RemoteKit"),
        .testTarget(name: "RemoteKitTests", dependencies: ["RemoteKit"], path: "Tests"),
    ]
)
