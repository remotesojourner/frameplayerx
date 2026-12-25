#!/usr/bin/env bash
# The depth library and model of the 2D to 3D experiment (README.md), into
# WORK/frame and WORK/pc.
#
#   tools/depth3d/build.sh [WORK]     # ~/.cache/frameplayerx-depth3d
#
# Needs git, cmake, ninja, g++, zig (pip's ziglang will do) and python3 with venv.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=${1:-$HOME/.cache/frameplayerx-depth3d}
sizes=${SIZES:-384x224}
ncnn=404c75f8d12363ec33efeea32c78664f69bbf09d
zipdepth=91f3fd21e131641f51e8d35736d1958350180e3a

mkdir -p "$work"/{bin,models,frame,pc}
cd "$work"

fetch() { # DIR URL COMMIT
    [ -d "$1/.git" ] && return
    git init -q "$1"
    git -C "$1" fetch -q --depth 1 "$2" "$3"
    git -C "$1" checkout -q FETCH_HEAD
}
fetch ZipDepth https://github.com/fabiotosi92/ZipDepth "$zipdepth"
if [ ! -d ncnn/.git ]; then
    fetch ncnn https://github.com/Tencent/ncnn "$ncnn"
    git -C ncnn submodule update -q --init --depth 1 glslang
    git -C ncnn apply "$here/ncnn-low-priority.patch"
fi

for tool in cc c++ ar ranlib; do
    case $tool in
    cc | c++) echo "exec zig $tool -target aarch64-linux-gnu.2.28 \"\$@\"" ;;
    *) echo "exec zig $tool \"\$@\"" ;;
    esac | sed '1i #!/bin/sh' > "bin/zig-$tool"
    chmod +x "bin/zig-$tool"
done

ncnn_build() { # NAME CMAKE_ARGS...
    local name=$1
    shift
    cmake -S ncnn -B "ncnn-$name" -G Ninja -DCMAKE_BUILD_TYPE=Release \
        -DCMAKE_INSTALL_PREFIX="$work/install-$name" -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
        -DNCNN_OPENMP=OFF -DNCNN_BUILD_TOOLS=OFF -DNCNN_BUILD_EXAMPLES=OFF \
        -DNCNN_BUILD_BENCHMARK=OFF -DNCNN_BUILD_TESTS=OFF "$@"
    cmake --build "ncnn-$name"
    cmake --install "ncnn-$name" > /dev/null
}
ncnn_build frame -DNCNN_VULKAN=ON -DNCNN_SVE=OFF \
    -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
    -DCMAKE_C_COMPILER="$work/bin/zig-cc" -DCMAKE_CXX_COMPILER="$work/bin/zig-c++" \
    -DCMAKE_AR="$work/bin/zig-ar" -DCMAKE_RANLIB="$work/bin/zig-ranlib"
# On the PC the model runs on the CPU: enough for pictures of a paused film.
ncnn_build pc -DNCNN_VULKAN=OFF

flags=(-std=c++17 -O2 -fPIC -shared -fvisibility=hidden -I"$here")
lib=install-frame/lib
bin/zig-c++ "${flags[@]}" -s -fvisibility-inlines-hidden -Iinstall-frame/include/ncnn \
    "$here/fpdepth.cpp" -o frame/libfpdepth.so -Wl,-soname,libfpdepth.so \
    "$lib/libncnn.a" "$lib/libglslang.a" "$lib/libglslang-default-resource-limits.a" -ldl -lpthread -lm
bin/zig-c++ -std=c++17 -O2 -I"$here" "$here/bench.cpp" -o frame/fpdbench \
    -Lframe -lfpdepth "-Wl,-rpath,\$ORIGIN" -lpthread
g++ "${flags[@]}" -s -Iinstall-pc/include/ncnn "$here/fpdepth.cpp" -o pc/libfpdepth.so \
    install-pc/lib/libncnn.a -ldl -lpthread -lm

if [ ! -d venv ]; then
    python3 -m venv venv
    venv/bin/pip install -q torch==2.11.0 torchvision==0.26.0 --index-url https://download.pytorch.org/whl/cpu
    venv/bin/pip install -q ncnn==1.0.20261020 pnnx==20261020 numpy opencv-python-headless
fi
read -ra list <<< "$sizes"
venv/bin/python "$here/convert.py" "$work" "${list[@]}"
for to in frame pc; do cp models/zipdepth_*.ncnn.{param,bin} "$to/"; done
ls -la frame pc
