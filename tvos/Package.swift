// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "TVSession",
    platforms: [.macOS(.v14), .tvOS(.v17)],
    targets: [
        .target(name: "TVSession", path: "Session"),
        .testTarget(name: "TVSessionTests", dependencies: ["TVSession"], path: "Tests"),
    ]
)
