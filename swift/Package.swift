// swift-tools-version: 5.9
// The Open Model Link client for Swift apps. Run ./build.sh first: it builds the Rust
// library into build/OmlClientFFI.xcframework and writes the generated Swift file into
// Sources/OpenModelLink/Generated. Neither is kept in the repository.
import PackageDescription

let package = Package(
    name: "OpenModelLink",
    platforms: [.iOS(.v15), .macOS(.v12)],
    products: [
        .library(name: "OpenModelLink", targets: ["OpenModelLink"])
    ],
    targets: [
        .binaryTarget(name: "OmlClientFFI", path: "build/OmlClientFFI.xcframework"),
        .target(
            name: "OpenModelLink",
            dependencies: ["OmlClientFFI"],
            // System frameworks and libraries the Rust library calls.
            linkerSettings: [
                .linkedFramework("SystemConfiguration"),
                .linkedFramework("Security"),
                .linkedFramework("Network", .when(platforms: [.iOS])),
                .linkedLibrary("resolv", .when(platforms: [.iOS])),
            ]
        ),
        .testTarget(name: "OpenModelLinkTests", dependencies: ["OpenModelLink"]),
    ]
)
