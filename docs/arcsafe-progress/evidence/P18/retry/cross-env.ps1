# P18 local experiment only. Run from the workspace root after preparing the tools.
@'
use std::{env,process::Command};
fn main() {
    let status = Command::new("zig.exe").args(["cc","-target","aarch64-macos"])
        .args(env::args_os().skip(1)).status().unwrap();
    std::process::exit(status.code().unwrap_or(1));
}
'@ | Set-Content target/p18/retry/p18cc.rs
rustc +stable target/p18/retry/p18cc.rs -o target/p18/retry/p18cc.exe
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$dir=(Resolve-Path target/p18/retry).Path
$env:CARGO_NET_OFFLINE="true"
$env:CARGO_TARGET_DIR="$dir\build"
$env:CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS="--sysroot=$dir\rust-std-1.100.0-aarch64-apple-darwin/rust-std-aarch64-apple-darwin"
$env:ZIG_GLOBAL_CACHE_DIR="$dir\zig-cache"
$env:ZIG_LOCAL_CACHE_DIR="$dir\zig-local"
$env:CC_aarch64_apple_darwin="$dir\p18cc.exe"
$env:AR_aarch64_apple_darwin="$dir\tools/ziglang/zig.exe ar"
$env:MACOSX_DEPLOYMENT_TARGET="13.0"
$env:PATH="$dir\tools/ziglang;$env:PATH"
$env:CRATE_CC_NO_DEFAULTS="1"
$env:CFLAGS_aarch64_apple_darwin="-fPIC -O1"
