"""Pin for the latest tested prebuilt PPC64 toolchain."""

DEFAULT_PPC64_TOOLCHAIN = "prebuilt"

NIGHTLY_TOOLCHAIN = {
    "hosts": {
        "linux": {
            "x86_64": {
                "sha256": "b546fbdbf15532f3e883e9c10406b2d1dc1681cda648d95cffa02ffaf47c34d4",
                "strip_prefix": "xbox360-toolchain-x86_64-unknown-linux-gnu",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-2098becb231e/xbox360-toolchain-x86_64-unknown-linux-gnu.tar.xz",
            },
        },
        "macos": {
            "arm64": {
                "sha256": "a2d8c8179b672a1a2aced7b298e15dc214b3ec6e276a823374c0346e488eb359",
                "strip_prefix": "xbox360-toolchain-aarch64-apple-darwin",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-2098becb231e/xbox360-toolchain-aarch64-apple-darwin.tar.xz",
            },
        },
        "windows": {
            "x86_64": {
                "sha256": "5fc145570fdf449d33e42841d189db5f74f1b7c6b63a38a67b00731d4a77fe2e",
                "strip_prefix": "xbox360-toolchain-x86_64-pc-windows-msvc",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-2098becb231e/xbox360-toolchain-x86_64-pc-windows-msvc.tar.gz",
            },
        },
    },
    "source_commit": "140a5587e9beede2b39f551353f518e5d2e3859e",
}
