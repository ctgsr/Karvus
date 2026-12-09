# karvus-muscriptor: runs MuScriptor (muscriptor.cpp, MIT) on raw audio for Karvus's
# "Convert to MIDI". Karvus starts it as a child process, so a crash or a GPU driver
# failure can't take Karvus down.
#
#   cmake -S tools/muscriptor -B build-muscriptor -G Ninja \
#         -DMUSCRIPTOR_SOURCE_DIR=/path/to/muscriptor.cpp
#   cmake --build build-muscriptor
#
# (shell.nix builds it with pinned sources; see tools/muscriptor/default.nix.)
cmake_minimum_required(VERSION 3.24)
project(karvus_muscriptor LANGUAGES C CXX)
set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(MUSCRIPTOR_SOURCE_DIR "" CACHE PATH "A checkout of muscriptor.cpp")
if(NOT MUSCRIPTOR_SOURCE_DIR)
    message(FATAL_ERROR "Set MUSCRIPTOR_SOURCE_DIR to a checkout of https://github.com/DamRsn/muscriptor.cpp")
endif()
set(MUSCRIPTOR_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(MUSCRIPTOR_BUILD_BENCH OFF CACHE BOOL "" FORCE)
add_subdirectory(${MUSCRIPTOR_SOURCE_DIR}/cpp muscriptor)
add_executable(karvus-muscriptor main.cpp)
target_link_libraries(karvus-muscriptor PRIVATE muscriptor_ggml)
install(TARGETS karvus-muscriptor RUNTIME DESTINATION bin)
