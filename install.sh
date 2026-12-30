#!/bin/sh
# Clone (or update) mx in the cache, build it, install it to ~/.local/bin/mx.
# MX_REPO and MX_BRANCH override the source.
set -eu

repo=${MX_REPO:-https://github.com/randomuser21-lab/mx.git}
branch=${MX_BRANCH:-main}
cache=${XDG_CACHE_HOME:-$HOME/.cache}/mx
bin_dir=$HOME/.local/bin

for cmd in git install; do
    command -v "$cmd" >/dev/null 2>&1 || {
        echo "mx install: missing dependency: $cmd" >&2
        exit 1
    }
done

if ! command -v cargo >/dev/null 2>&1; then
    echo "mx install: cargo not found, installing Rust via rustup..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    export PATH="$HOME/.cargo/bin:$PATH"
fi

mkdir -p "$(dirname "$cache")" "$bin_dir"

if [ -d "$cache/.git" ]; then
    git -C "$cache" pull --ff-only </dev/null
else
    rm -rf "$cache"
    git clone --depth 1 --branch "$branch" "$repo" "$cache" </dev/null
fi

cd "$cache"
cargo build --profile dist </dev/null
install -m 755 target/dist/mx "$bin_dir/mx"

case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) echo "mx install: $bin_dir is not in your PATH" >&2 ;;
esac
echo "mx installed to $bin_dir/mx. Run 'mx doctor' to check tmux and harnesses."
