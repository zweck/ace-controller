cmake_minimum_required(VERSION 3.16)
project(ace_whisper_wasm C CXX)

set(CMAKE_C_STANDARD 11)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

if (NOT DEFINED WHISPER_CPP_DIR)
    message(FATAL_ERROR "Pass -DWHISPER_CPP_DIR=/path/to/whisper.cpp")
endif()

# Keep local source paths out of bundled assertion messages.
add_compile_options("-ffile-prefix-map=${WHISPER_CPP_DIR}=whisper.cpp"
                    "-ffile-prefix-map=${CMAKE_CURRENT_SOURCE_DIR}=whisper/wasm")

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
set(GGML_CPU_REPACK OFF CACHE BOOL "" FORCE)

set(CMAKE_SYSTEM_PROCESSOR "wasm32")
add_subdirectory(${WHISPER_CPP_DIR}/ggml ${CMAKE_CURRENT_BINARY_DIR}/ggml)

add_executable(whisper-wasm
    ${WHISPER_CPP_DIR}/src/whisper.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/ace_whisper_wasm.cpp
)

target_include_directories(whisper-wasm PRIVATE
    ${WHISPER_CPP_DIR}/include
    ${WHISPER_CPP_DIR}/src
    ${WHISPER_CPP_DIR}/ggml/include
)

target_compile_definitions(whisper-wasm PRIVATE
    WHISPER_VERSION="1.8.3"
    GGML_USE_CPU
)

target_compile_options(whisper-wasm PRIVATE
    -O3
    -msimd128
    -fwasm-exceptions
    -Wno-deprecated-declarations
)

target_link_libraries(whisper-wasm PRIVATE ggml)

set_target_properties(whisper-wasm PROPERTIES
    SUFFIX ".js"
    LINK_FLAGS "\
        -O3 \
        -msimd128 \
        -fwasm-exceptions \
        -sMODULARIZE=1 \
        -sEXPORT_NAME=createAceWhisperModule \
        -sENVIRONMENT=worker \
        -sFILESYSTEM=0 \
        -sALLOW_MEMORY_GROWTH=1 \
        -sINITIAL_MEMORY=134217728 \
        -sMAXIMUM_MEMORY=1073741824 \
        -sSTACK_SIZE=5242880 \
        -sEXPORTED_FUNCTIONS=['_ace_whisper_init','_ace_whisper_free','_ace_whisper_transcribe','_ace_whisper_last_text','_ace_whisper_version','_malloc','_free'] \
        -sEXPORTED_RUNTIME_METHODS=['HEAPU8','HEAPF32','UTF8ToString','stringToUTF8','lengthBytesUTF8'] \
    "
)
