// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "SMSGateDashboard",
    platforms: [.iOS(.v17), .macOS(.v13)],
    targets: [
        .target(name: "GateModel", path: "Core"),
        .testTarget(name: "GateModelTests", dependencies: ["GateModel"], path: "Tests")
    ]
)
