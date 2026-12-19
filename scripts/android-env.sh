# Flowy Android derleme ortamı (Git Bash). Kullanım: source scripts/android-env.sh
export ANDROID_HOME="$(cygpath -m "${LOCALAPPDATA}/Android/Sdk")"
export ANDROID_JAR="$ANDROID_HOME/platforms/android-35/android.jar"
export PATH="$(cygpath -u "$ANDROID_HOME")/build-tools/35.0.0:$(cygpath -u "$ANDROID_HOME")/platform-tools:$PATH"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
export ANDROID_NDK_VERSION="${ANDROID_NDK_VERSION:-30.0.16248370}"
export ANDROID_NDK_ROOT="$ANDROID_HOME/ndk/$ANDROID_NDK_VERSION"
export ANDROID_NDK_HOME="$ANDROID_NDK_ROOT"
export ANDROID_NDK="$ANDROID_NDK_ROOT"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-C:/Users/Alperen/Documents/flowy/target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"
export CARGO_INCREMENTAL=0
export CMAKE_TOOLCHAIN_FILE_x86_64_linux_android="$ANDROID_NDK_HOME/build/cmake/android.toolchain.cmake"
export CMAKE_TOOLCHAIN_FILE_aarch64_linux_android="$ANDROID_NDK_HOME/build/cmake/android.toolchain.cmake"
