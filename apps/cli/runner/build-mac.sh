#!/bin/sh
# Linux release builder. Zig supplies libc headers and link metadata. The only
# framework inputs are names from the locked Rust bindings, never an Apple SDK.
set -eu
case "$(uname -m)" in
  x86_64)
    wheel=9d/ef/494f128ea7ec3345850bbd75d2cb7b987006fb5601c37543e8fa83e5e3d4/ziglang-0.14.1-py3-none-manylinux_2_12_x86_64.manylinux2010_x86_64.musllinux_1_1_x86_64.whl
    digest=6944b259397bceff3ac37784a30974f7777f14c01ae5bb5d2b9f5f7464c15b97f62b3e7ccfc6f6ac46a4ddcb4b971409 ;;
  aarch64)
    wheel=94/84/2ca431d4f7984a260b5115a5ab130c1459d0b0ed08c5ae7d4093e52cb4a3/ziglang-0.14.1-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl
    digest=3915cb9486872cb1f3cce295054ccef1644449f4d73bb9b13920a24623bad7eb9f91807c1c6e0999ba6b2be7e32a4ba5 ;;
  *) exit 1 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsS --retry 3 "https://files.pythonhosted.org/packages/$wheel" -o "$work/zig.whl"
echo "$digest  $work/zig.whl" | sha384sum -c -
unzip -q "$work/zig.whl" -d "$work"
export PATH="$work/ziglang:$PATH" SDKROOT="$work/ziglang/lib/libc/darwin"
export MACOSX_DEPLOYMENT_TARGET=12.0
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')" --target aarch64-apple-darwin --target x86_64-apple-darwin

# Text-based stubs name imports only. At runtime dyld loads the system frameworks.
for name in CoreFoundation Security; do
    case $name in
        CoreFoundation) prefix=CF; crate=core-foundation-sys ;;
        Security) prefix=Sec; crate=security-framework-sys ;;
    esac
    mkdir "$work/$name.framework"
    symbols=$(grep -rhoE '\bk?'"$prefix"'[[:alnum:]_]+' "$CARGO_HOME"/registry/src/*/"$crate"-*/src |
        sort -u | sed 's/^/_/' | paste -sd,)
    cat > "$work/$name.framework/$name.tbd" <<STUB
--- !tapi-tbd
tbd-version: 4
targets: [ arm64-macos, x86_64-macos ]
install-name: /System/Library/Frameworks/$name.framework/Versions/A/$name
exports:
  - targets: [ arm64-macos, x86_64-macos ]
    symbols: [ $symbols ]
...
STUB
done
for lib in c m; do ln -s libSystem.tbd "$SDKROOT/lib$lib.tbd"; done
cat > "$SDKROOT/libiconv.tbd" <<'STUB'
--- !tapi-tbd
tbd-version: 4
targets: [ arm64-macos, x86_64-macos ]
install-name: /usr/lib/libiconv.2.dylib
exports:
  - targets: [ arm64-macos, x86_64-macos ]
    symbols: [ _iconv, _iconv_open, _iconv_close ]
...
STUB

# cc-rs would append a second, incompatible target triple to Zig's arguments.
export CRATE_CC_NO_DEFAULTS=1
export RUSTFLAGS="-C linker=rust-lld -C linker-flavor=ld64.lld -L native=$SDKROOT -L framework=$work"
mkdir -p /output
for arch in aarch64 x86_64; do
    target="$arch-apple-darwin"
    env "CC_${arch}_apple_darwin=zig cc -target $arch-macos.12.0" \
        "AR_${arch}_apple_darwin=zig ar" "CFLAGS_${arch}_apple_darwin=-O3" \
        cargo build --release --locked --offline --target "$target"
    if [ "$arch" = aarch64 ]; then arch=arm64; fi
    cp "target/$target/release/hamster" "/output/hamster-darwin-$arch"
done
