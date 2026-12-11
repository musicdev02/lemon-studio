#!/usr/bin/env bash
# Builds Lemon Studio for Android (arm64-v8a): the program as liblemonstudio_android.so (crates/lemonstudio/src/lib.rs),
# packed with the manifest into target/android/lemonstudio.apk and signed.
#
# Needs: Rust with the aarch64-linux-android target, and the Android SDK (ANDROID_HOME: build-tools and a platform) and
# NDK (ANDROID_NDK_HOME). The signing key is KEYSTORE (with KEYSTORE_PASS), else a debug key made in target/android.
#
# Left out on Android: VST 3, VST 2 and FL Studio's native plugins (desktop binaries), the plugin windows, MIDI ports
# (midir has no Android backend), the control socket, and the MP3 and Ogg encoders.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:?Set ANDROID_HOME to the Android SDK}}
ndk=${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:?Set ANDROID_NDK_HOME to the Android NDK}}
api=26
target=aarch64-linux-android
abi=arm64-v8a
out=$root/target/android
build_tools=$(ls -d "$sdk"/build-tools/* | sort -V | tail -1)
platform=$(ls -d "$sdk"/platforms/android-* | sort -V | tail -1)
llvm=$(ls -d "$ndk"/toolchains/llvm/prebuilt/*-x86_64 | head -1)

# The NDK's compilers for the C and C++ the crates build (cc), and its linker.
export CC_aarch64_linux_android=$llvm/bin/$target$api-clang
export CXX_aarch64_linux_android=$llvm/bin/$target$api-clang++
export AR_aarch64_linux_android=$llvm/bin/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$CC_aarch64_linux_android
export BINDGEN_EXTRA_CLANG_ARGS_aarch64_linux_android="--sysroot=$llvm/sysroot --target=$target$api"

# Every stock plugin, and the parts of the program Android has (see above).
stock=$(grep -o '"stock-[a-z0-9-]*"' "$root/crates/lemonstudio/Cargo.toml" | tr -d '"' | sort -u | paste -sd, -)
cargo build --manifest-path "$root/Cargo.toml" --locked --release --target $target -p lemonstudio --lib \
    --no-default-features --features "device,export-flac,$stock"

rm -rf "$out/apk"
mkdir -p "$out/apk/lib/$abi" "$out/res/mipmap"
cp "$root/target/$target/release/liblemonstudio_android.so" "$out/apk/lib/$abi/"
# The C++ the time stretcher is built with links the NDK's shared C++ library (cc's default on Android).
cp "$llvm/sysroot/usr/lib/$target/libc++_shared.so" "$out/apk/lib/$abi/"
"$llvm/bin/llvm-strip" --strip-unneeded "$out/apk/lib/$abi/"*.so

# The launcher icon, then the manifest and resources linked against the platform.
cp "$root/docs/assets/mark.png" "$out/res/mipmap/ic_launcher.png"
"$build_tools/aapt2" compile --dir "$out/res" -o "$out/res.zip"
"$build_tools/aapt2" link -o "$out/unaligned.apk" -I "$platform/android.jar" --manifest "$root/android/AndroidManifest.xml" "$out/res.zip"
# The libraries go in uncompressed (extractNativeLibs is off: they are loaded from the APK).
(cd "$out/apk" && zip -q -0 -r "$out/unaligned.apk" lib)
"$build_tools/zipalign" -f -p 4 "$out/unaligned.apk" "$out/aligned.apk"

keystore=${KEYSTORE:-$out/debug.keystore}
pass=${KEYSTORE_PASS:-android}
if [ ! -f "$keystore" ]; then
    keytool -genkeypair -keystore "$keystore" -storepass "$pass" -keypass "$pass" -alias lemonstudio -keyalg RSA \
        -keysize 2048 -validity 10000 -dname "CN=Lemon Studio Debug" >/dev/null
fi
"$build_tools/apksigner" sign --ks "$keystore" --ks-pass "pass:$pass" --out "$out/lemonstudio.apk" "$out/aligned.apk"
"$build_tools/apksigner" verify "$out/lemonstudio.apk"
echo "Built $out/lemonstudio.apk"
