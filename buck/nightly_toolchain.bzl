"""Generated pin for the latest tested prebuilt PPC64 toolchain."""

DEFAULT_PPC64_TOOLCHAIN = "prebuilt"

NIGHTLY_TOOLCHAIN = {
    "hosts": {
        "linux": {
            "x86_64": {
                "sha256": "a5b2f03807a11cf5ae2b44cf70b979bdafc8670dba79f701b5ace8db0a0bb026",
                "strip_prefix": "xbox360-toolchain-x86_64-unknown-linux-gnu",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-09c6abb6d158/xbox360-toolchain-x86_64-unknown-linux-gnu.tar.xz",
            },
        },
        "macos": {
            "arm64": {
                "sha256": "66aca62954608611b717dc5ea99bde813cdefa97961884f295367fba6adce072",
                "strip_prefix": "xbox360-toolchain-aarch64-apple-darwin",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-09c6abb6d158/xbox360-toolchain-aarch64-apple-darwin.tar.xz",
            },
        },
        "windows": {
            "x86_64": {
                "sha256": "d3dd62b676059f24159cafdf2d4aa5f302039fa4fe7f682779ee33a1d6ffa35f",
                "strip_prefix": "xbox360-toolchain-x86_64-pc-windows-msvc",
                "url": "https://github.com/landaire/xenon-forge/releases/download/toolchain-nightly-09c6abb6d158/xbox360-toolchain-x86_64-pc-windows-msvc.tar.gz",
            },
        },
    },
    "source_commit": "97d618053da2b69761be4e5a5dc5689bb3610cd6",
}
