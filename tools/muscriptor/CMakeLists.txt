# The MuScriptor helper for Karvus's "Convert to MIDI" (main.cpp over muscriptor.cpp, MIT).
# `cargo build` builds this (build.rs) and links the karvus_muscriptor library and its
# dependencies into karvus, which runs it as a child process (`karvus --muscriptor-helper`),
# so a crash or a GPU driver failure can't take Karvus down. The karvus-muscriptor program
# is the same helper on its own (build.rs reads its link line). By hand:
#
#   cmake -S tools/muscriptor -B build-muscriptor -DCMAKE_BUILD_TYPE=Release
#   cmake --build build-muscriptor
#
# muscriptor.cpp is fetched at the commit below (it pins its own ggml), unless
# MUSCRIPTOR_SOURCE_DIR names a checkout (shell.nix passes hash-checked copies of both).
cmake_minimum_required(VERSION 3.24)
project(karvus_muscriptor LANGUAGES C CXX)
set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
# linked into karvus, a position-independent executable
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
if(NOT CMAKE_BUILD_TYPE AND NOT CMAKE_CONFIGURATION_TYPES)
    set(CMAKE_BUILD_TYPE Release CACHE STRING "" FORCE)
endif()

# the commit NeuralNote 2.2 uses; keep sources.nix in step
set(KARVUS_MUSCRIPTOR_COMMIT 6edb16425d1d6b4c2a13f062659777066a2424c9)
set(MUSCRIPTOR_SOURCE_DIR "" CACHE PATH "A checkout of muscriptor.cpp (empty: fetch the pinned commit)")
include(FetchContent)
FetchContent_Declare(muscriptor
    GIT_REPOSITORY https://github.com/DamRsn/muscriptor.cpp.git
    GIT_TAG        ${KARVUS_MUSCRIPTOR_COMMIT}
    GIT_SHALLOW    FALSE
    SOURCE_SUBDIR  cpp
)
if(MUSCRIPTOR_SOURCE_DIR)
    set(FETCHCONTENT_SOURCE_DIR_MUSCRIPTOR ${MUSCRIPTOR_SOURCE_DIR})
endif()

# One ggml-cpu per x86-64 level, picked at run time, when the LLVM tools it needs are
# there (and not with cl.exe, which can't build them); otherwise one portable ggml-cpu.
if(NOT DEFINED MUSCRIPTOR_CPU_VARIANTS)
    find_program(KARVUS_LLVM_OBJCOPY llvm-objcopy)
    if(KARVUS_LLVM_OBJCOPY AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|AMD64|amd64"
       AND NOT (MSVC AND NOT CMAKE_CXX_COMPILER_ID STREQUAL "Clang"))
        set(MUSCRIPTOR_CPU_VARIANTS ON CACHE BOOL "")
    else()
        set(MUSCRIPTOR_CPU_VARIANTS OFF CACHE BOOL "")
    endif()
endif()

# The Vulkan backend (on when the SDK and glslc are found) builds a nested shader
# generator that needs a compiler from the environment on Windows: without one, CPU only.
if(WIN32 AND NOT DEFINED MUSCRIPTOR_VULKAN AND NOT (DEFINED ENV{CC} AND DEFINED ENV{CXX}))
    find_program(KARVUS_HOST_CL cl)
    if(NOT KARVUS_HOST_CL)
        set(MUSCRIPTOR_VULKAN OFF CACHE BOOL "")
    endif()
endif()

# ggml's Vulkan backend also needs the SPIR-V headers (a package of their own on most
# distributions): without them, build for the CPU instead of failing. The same search as ggml's.
if(NOT DEFINED MUSCRIPTOR_VULKAN)
    if(DEFINED ENV{VULKAN_SDK})
        list(APPEND CMAKE_PREFIX_PATH "$ENV{VULKAN_SDK}")
    endif()
    find_package(SPIRV-Headers CONFIG QUIET)
    if(NOT SPIRV-Headers_FOUND)
        message(WARNING "SPIR-V headers not found: MuScriptor is built without its Vulkan (GPU) backend")
        set(MUSCRIPTOR_VULKAN OFF CACHE BOOL "")
    endif()
endif()

set(MUSCRIPTOR_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(MUSCRIPTOR_BUILD_BENCH OFF CACHE BOOL "" FORCE)
FetchContent_MakeAvailable(muscriptor)
# stem separation: BSRoformer.cpp (third_party/bsroformer) on the same ggml
set(BSR ${CMAKE_CURRENT_SOURCE_DIR}/../../third_party/bsroformer)
add_library(karvus_muscriptor STATIC main.cpp ../separate/separate.cpp ${BSR}/model.cpp ${BSR}/inference.cpp ${BSR}/utils.cpp)
target_include_directories(karvus_muscriptor PRIVATE ${BSR})
target_link_libraries(karvus_muscriptor PUBLIC muscriptor_ggml)
add_executable(karvus-muscriptor exe.cpp)
target_link_libraries(karvus-muscriptor PRIVATE karvus_muscriptor)
install(TARGETS karvus-muscriptor RUNTIME DESTINATION bin)
