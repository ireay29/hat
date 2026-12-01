#!/bin/sh
set -eu

fail() {
    printf 'Hat installer: %s\n' "$1" >&2
    exit 1
}

# SHA-256 of the executable inside each published Apple Silicon release ZIP.
is_published_binary() {
    checksum=$(shasum -a 256 < "$1") || return 1
    case "${checksum%% *}" in
        975d11d5e957a73884dbc19eb33f802ee7b9210ef13263d048dd6b41d4dfb6d2) return 0 ;; # 0.1.0
        cb955bcfc62f14b7c1b7cb3cfc32e6391be50baf00474a013672285aadf055a5) return 0 ;; # 0.1.1
        b1d77ec0df88f1716dabcc5a89d5bc0cffbe99fbf99b8ace43db17273f9875b6) return 0 ;; # 1.0.0
        *) return 1 ;;
    esac
}

main() {
    upgrade=false
    case "$#:${1:-}" in
        0:) ;;
        1:--upgrade) upgrade=true ;;
        *) fail 'Usage: sh install.sh [--upgrade]' ;;
    esac
    version=1.0.0
    zip_sha256=f8c042bc0793906c4f91cc9e1dae210b706e3779ad2a15d977e000ca4cf7f2d5
    url="https://github.com/ireay29/hat/releases/download/v$version/hat-$version-macos-arm64.zip"

    case "$(uname -sm)" in
        'Darwin arm64') ;;
        'Darwin x86_64')
            [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ] ||
                fail 'The prebuilt binary requires an Apple Silicon Mac.'
            ;;
        *) fail 'The prebuilt binary requires an Apple Silicon Mac.' ;;
    esac

    bin_dir="${HOME:?HOME must be set}/.local/bin"
    destination="$bin_dir/hat"
    mkdir -p "$bin_dir"
    stage=$(mktemp -d "$bin_dir/.hat-install.XXXXXXXX")
    trap 'rm -rf "$stage"' 0
    trap 'exit 1' HUP INT TERM

    curl -fsSL "$url" -o "$stage/hat.zip" || fail 'Could not download the release ZIP.'
    checksum=$(shasum -a 256 < "$stage/hat.zip")
    [ "${checksum%% *}" = "$zip_sha256" ] || fail 'The downloaded ZIP failed its SHA-256 check.'

    unzip -p "$stage/hat.zip" hat > "$stage/hat"
    chmod 755 "$stage/hat"
    installed_version=$("$stage/hat" --version)
    [ "$installed_version" = "hat $version" ] || fail 'Unexpected version in the release ZIP.'

    # Publish the verified executable in one step, even if two installers run at once.
    if ! ln "$stage/hat" "$bin_dir" 2>/dev/null; then
        [ ! -L "$destination" ] && [ -f "$destination" ] && [ -x "$destination" ] ||
            fail "Expected a regular executable at $destination."
        if ! cmp -s "$stage/hat" "$destination"; then
            is_published_binary "$destination" ||
                fail "Unrecognized executable at $destination. Move it aside yourself before installing Hat."
            [ "$upgrade" = true ] || fail "Use --upgrade to replace the earlier Hat release at $destination."
            mv -fh "$stage/hat" "$destination" || fail "Could not replace $destination."
        fi
    fi

    printf '%s installed at %s\n' "$installed_version" "$destination"
    if [ "$(command -v hat || true)" != "$destination" ]; then
        printf '%s\n' 'To use this copy, run the line below. For future zsh sessions, also add it to ~/.zshrc.' \
            'export PATH="$HOME/.local/bin:$PATH"'
    fi
}

main "$@"
