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
        6cb78747181f02b11a2513089f7190ff3bcb3be2f7c176a15f4537935376135a) return 0 ;; # 1.0.0
        3ac1c56d966248f57db3b81d0573f7b3e08bedb679ea5cb999c5ca3342dd37b3) return 0 ;; # 1.0.1
        *) return 1 ;;
    esac
}

check_existing_binary() {
    [ ! -L "$destination" ] && [ -f "$destination" ] && [ -x "$destination" ] ||
        fail "Expected a regular executable at $destination."
    cmp -s "$stage/hat" "$destination" && return 0
    is_published_binary "$destination" ||
        fail "Unrecognized executable at $destination. Move it aside yourself before installing Hat."
    [ "$upgrade" = true ] || fail "Use --upgrade to replace the earlier Hat release at $destination."
}

install_notices() {
    # The 0.1.x release ZIPs shipped only the dependency notices.
    case "$version" in
        0.1.0|0.1.1) set -- THIRD-PARTY-NOTICES.txt ;;
        *) set -- LICENSE THIRD-PARTY-NOTICES.txt COPYRIGHT-library.html ;;
    esac
    for file do
        unzip -p "$stage/hat.zip" "$file" > "$stage/$file" && [ -s "$stage/$file" ] ||
            fail "Missing license document $file in the release ZIP."
    done
    license_dir="$HOME/.local/share"
    mkdir -p "$license_dir"
    for part in hat licenses "$version"; do
        license_dir="$license_dir/$part"
        [ ! -L "$license_dir" ] || fail "Expected a directory at $license_dir."
        mkdir -p "$license_dir"
    done
    notice_stage=$(mktemp -d "$license_dir/.hat-notices.XXXXXXXX")
    for file do
        cp "$stage/$file" "$notice_stage/$file"
        if ! ln "$notice_stage/$file" "$license_dir" 2>/dev/null; then
            [ ! -L "$license_dir/$file" ] && [ -f "$license_dir/$file" ] &&
                cmp -s "$notice_stage/$file" "$license_dir/$file" ||
                fail "A different file already exists at $license_dir/$file."
        fi
    done
}

main() {
    upgrade=false
    case "$#:${1:-}" in
        0:) ;;
        1:--upgrade) upgrade=true ;;
        *) fail 'Usage: sh install.sh [--upgrade]' ;;
    esac
    version=1.0.1
    zip_sha256=f25eb9b2565b8244775b8c9d6cab2077f594cd4d6a91ae5a8a125fd54edb5c31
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
    notice_stage=
    trap 'rm -rf "$stage"; if [ -n "$notice_stage" ]; then rm -rf "$notice_stage"; fi' 0
    trap 'exit 1' HUP INT TERM

    curl -fsSL "$url" -o "$stage/hat.zip" || fail 'Could not download the release ZIP.'
    checksum=$(shasum -a 256 < "$stage/hat.zip")
    [ "${checksum%% *}" = "$zip_sha256" ] || fail 'The downloaded ZIP failed its SHA-256 check.'

    unzip -p "$stage/hat.zip" hat > "$stage/hat"
    chmod 755 "$stage/hat"
    installed_version=$("$stage/hat" --version)
    [ "$installed_version" = "hat $version" ] || fail 'Unexpected version in the release ZIP.'

    if [ -e "$destination" ] || [ -L "$destination" ]; then
        check_existing_binary
    fi
    install_notices
    # Publish only after all notices are available. Recheck a concurrent install.
    if ! ln "$stage/hat" "$bin_dir" 2>/dev/null; then
        check_existing_binary
        if ! cmp -s "$stage/hat" "$destination"; then
            mv -fh "$stage/hat" "$destination" || fail "Could not replace $destination."
        fi
    fi

    printf '%s installed at %s\n' "$installed_version" "$destination"
    printf 'License documents: %s\n' "$license_dir"
    if [ "$(command -v hat || true)" != "$destination" ]; then
        printf '%s\n' 'To use this copy, run the line below. For future zsh sessions, also add it to ~/.zshrc.' \
            'export PATH="$HOME/.local/bin:$PATH"'
    fi
}

main "$@"
