#!/bin/sh
set -eu

fail() {
    printf 'Hat installer: %s\n' "$1" >&2
    exit 1
}

main() {
    version=0.1.0
    zip_sha256=c82c699980b2c74f85619aa3305f3bee4efc350f653a0dd23f2239e331b77611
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

    curl -fsSL "$url" -o "$stage/hat.zip"
    checksum=$(shasum -a 256 < "$stage/hat.zip")
    [ "${checksum%% *}" = "$zip_sha256" ] || fail 'The downloaded ZIP failed its SHA-256 check.'

    unzip -p "$stage/hat.zip" hat > "$stage/hat"
    chmod 755 "$stage/hat"
    installed_version=$("$stage/hat" --version)
    [ "$installed_version" = "hat $version" ] || fail 'Unexpected version in the release ZIP.'

    # Publish the verified executable in one step, even if two installers run at once.
    if ! ln "$stage/hat" "$bin_dir" 2>/dev/null; then
        if [ -L "$destination" ] || [ ! -f "$destination" ] || [ ! -x "$destination" ] ||
            ! cmp -s "$stage/hat" "$destination"; then
            fail "Could not install $destination. Check the directory permissions or move any existing hat executable before retrying."
        fi
    fi

    printf '%s installed at %s\n' "$installed_version" "$destination"
    if [ "$(command -v hat || true)" != "$destination" ]; then
        printf '%s\n' 'To use this copy, run the line below. For future zsh sessions, also add it to ~/.zshrc.' \
            'export PATH="$HOME/.local/bin:$PATH"'
    fi
}

# Run only after the complete function has been read when this script is piped to sh.
main
