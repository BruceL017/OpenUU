cmake_minimum_required(VERSION 3.22.1)
project(openuu_jni LANGUAGES C CXX)

set(OPENUU_CORE_INCLUDE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../../../../crates/openuu-core/include")
option(OPENUU_PLAY "Build the Google Play controller without local hosting" OFF)
if(OPENUU_PLAY)
    set(OPENUU_CORE_STATIC_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../../../build/play-core/${ANDROID_ABI}/libopenuu_core.a")
else()
    set(OPENUU_CORE_STATIC_LIB "${CMAKE_CURRENT_SOURCE_DIR}/../jniLibs-static/${ANDROID_ABI}/libopenuu_core.a")
endif()

if(NOT EXISTS "${OPENUU_CORE_STATIC_LIB}")
    message(FATAL_ERROR "libopenuu_core.a not found at ${OPENUU_CORE_STATIC_LIB}. Run scripts/build-android.sh first.")
endif()

add_library(openuu_core STATIC IMPORTED)
set_target_properties(openuu_core PROPERTIES
    IMPORTED_LOCATION "${OPENUU_CORE_STATIC_LIB}"
)

add_library(openuu_jni SHARED openuu_jni.cpp)
target_include_directories(openuu_jni PRIVATE "${OPENUU_CORE_INCLUDE_DIR}")

if(OPENUU_PLAY)
    target_compile_definitions(openuu_jni PRIVATE OPENUU_PLAY=1)
    # Only the JNI entry points are public. Drop unused Rust FFI functions too.
    target_link_options(openuu_jni PRIVATE "-Wl,--exclude-libs,ALL" "-Wl,--gc-sections")
endif()

find_library(log-lib log)
find_library(android-lib android)

target_link_libraries(openuu_jni
    openuu_core
    ${log-lib}
    ${android-lib}
    m
    dl
)

# Android 15/16/17 16KB ELF page alignment compatibility
target_link_options(openuu_jni PRIVATE "-Wl,-z,max-page-size=16384")
