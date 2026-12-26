#!/bin/sh
# Installs giti from GitHub Releases.
#
# GITI_VERSION      a version such as 0.1.0 (default: the latest)
# GITI_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
set -eu

fail() {
    echo "giti: $1" >&2
    exit 1
}

# Shows how to add $dir to PATH in the user's shell.
path_hint() {
    line="export PATH=\"$dir:\$PATH\""
    shell="${SHELL:-sh}"
    case "${shell##*/}" in
        zsh) command="echo '$line' >> ~/.zshrc" ;;
        bash)
            # Terminals on macOS open login shells, which skip .bashrc.
            if [ "$(uname -s)" = Darwin ]; then
                command="echo '$line' >> ~/.bash_profile"
            else
                command="echo '$line' >> ~/.bashrc"
            fi
            ;;
        fish) command="fish_add_path \"$dir\"" ;;
        *) command="$line" ;;
    esac
    echo
    echo "$dir is not in your PATH. To add it, run this and open a new terminal:"
    echo
    echo "    $command"
}

main() {
    repo="https://github.com/rakunlabs/giti"
    dir="${GITI_INSTALL_DIR:-$HOME/.local/bin}"

    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        arm64 | aarch64) arch=aarch64 ;;
        *) fail "there is no binary for $(uname -m), see $repo#install" ;;
    esac
    case "$(uname -s)" in
        Linux) target="$arch-unknown-linux-musl" ;;
        Darwin) target="$arch-apple-darwin" ;;
        *) fail "there is no binary for $(uname -s), see $repo#install" ;;
    esac

    if [ -n "${GITI_VERSION:-}" ]; then
        base="$repo/releases/download/v${GITI_VERSION#v}"
    else
        base="$repo/releases/latest/download"
    fi
    file="giti-$target.tar.gz"

    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading $base/$file"
    curl -fsSL -o "$tmp/$file" "$base/$file" || fail "could not download $file"
    curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" || fail "could not download the checksums"

    expected="$(awk -v file="$file" '$2 == file { print $1 }' "$tmp/SHA256SUMS")"
    if command -v sha256sum >/dev/null 2>&1; then
        actual="$(sha256sum "$tmp/$file")"
    else
        actual="$(shasum -a 256 "$tmp/$file")"
    fi
    if [ -z "$expected" ] || [ "${actual%% *}" != "$expected" ]; then
        fail "the checksum of $file does not match"
    fi

    tar -xzf "$tmp/$file" -C "$tmp" giti
    mkdir -p "$dir"
    # A move replaces the binary even while giti is running.
    cp "$tmp/giti" "$dir/.giti.new"
    chmod 755 "$dir/.giti.new"
    mv "$dir/.giti.new" "$dir/giti"
    echo "Installed $("$dir/giti" --version) to $dir/giti"

    case ":$PATH:" in
        *":$dir:"*) ;;
        *) path_hint ;;
    esac
}

main
