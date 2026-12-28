cmake_minimum_required(VERSION 3.16)
project(ace_whisper_jni C CXX)

set(CMAKE_C_STANDARD 11)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

if (NOT DEFINED WHISPER_CPP_DIR)
    message(FATAL_ERROR "Pass -DWHISPER_CPP_DIR=/path/to/whisper.cpp")
endif()

# Keep local source paths out of bundled assertion messages.
add_compile_options("-ffile-prefix-map=${WHISPER_CPP_DIR}=whisper.cpp"
                    "-ffile-prefix-map=${CMAKE_CURRENT_SOURCE_DIR}=android/jni")

set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(GGML_OPENMP OFF CACHE BOOL "" FORCE)
set(GGML_METAL OFF CACHE BOOL "" FORCE)
set(GGML_CUDA OFF CACHE BOOL "" FORCE)
set(GGML_VULKAN OFF CACHE BOOL "" FORCE)
set(GGML_BLAS OFF CACHE BOOL "" FORCE)
set(GGML_ACCELERATE OFF CACHE BOOL "" FORCE)
set(GGML_LLAMAFILE OFF CACHE BOOL "" FORCE)
set(GGML_RPC OFF CACHE BOOL "" FORCE)
set(GGML_SYCL OFF CACHE BOOL "" FORCE)
set(GGML_OPENCL OFF CACHE BOOL "" FORCE)
set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(GGML_CCACHE OFF CACHE BOOL "" FORCE)

if (ANDROID_ABI STREQUAL "arm64-v8a")
    set(GGML_CPU_ARM_ARCH "armv8-a" CACHE STRING "" FORCE)
endif()

add_subdirectory(${WHISPER_CPP_DIR}/ggml ${CMAKE_CURRENT_BINARY_DIR}/ggml)

find_library(LOG_LIB log)
find_library(ANDROID_LIB android)

add_library(ace_whisper SHARED
    ${WHISPER_CPP_DIR}/src/whisper.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/ace_whisper_jni.cpp
)

target_include_directories(ace_whisper PRIVATE
    ${WHISPER_CPP_DIR}/include
    ${WHISPER_CPP_DIR}/src
    ${WHISPER_CPP_DIR}/ggml/include
)

target_compile_definitions(ace_whisper PRIVATE
    WHISPER_VERSION="1.8.3"
    GGML_USE_CPU
)

target_compile_options(ace_whisper PRIVATE
    -O3
    -fvisibility=hidden
    -fvisibility-inlines-hidden
    -ffunction-sections
    -fdata-sections
    -Wno-deprecated-declarations
)

target_link_options(ace_whisper PRIVATE
    -Wl,--gc-sections
    -Wl,--exclude-libs,ALL
    -Wl,-z,max-page-size=16384
)

target_link_libraries(ace_whisper PRIVATE
    ggml
    ${LOG_LIB}
    ${ANDROID_LIB}
)
