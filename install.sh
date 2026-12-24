#!/usr/bin/env bash
# Builds podsd and installs it for the current user:
#   ~/.local/bin/{podsd,podsctl}
#   ~/.config/systemd/user/podsd.service
#   ~/.local/share/dbus-1/services/io.github.madeitdisfar.Podsd.service (D-Bus activation)
# Then starts it now and at every login. `./install.sh --uninstall` removes it all,
# the KU100 below too (the saved devices file in ~/.local/share/podsd is kept).
#
# It also offers SADIE II's KU100 head model for spatial audio (38 MB from
# zenodo.org, Apache-2.0), into ~/.local/share/podsd/hrtf. Without it, spatial
# audio uses libmysofa's MIT KEMAR. `--ku100` / `--no-ku100` answer ahead of time.
set -euo pipefail
cd "$(dirname "$0")"

bin="$HOME/.local/bin"
units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
dbus="${XDG_DATA_HOME:-$HOME/.local/share}/dbus-1/services"
hrtf="${XDG_DATA_HOME:-$HOME/.local/share}/podsd/hrtf"

# The KU100 head model: only this exact file can be installed. The URLs are
# fixed (one versioned Zenodo record), HTTPS only, redirects included; the zip
# is checked before it's opened, and the one file taken from it after.
ku100_zip_url="https://zenodo.org/api/records/12092466/files/D1_HRIR_SOFA.zip/content"
ku100_zip_sha256="366321fa78f211bacc0ec6bea96701625b196a5db54ec16748b0eab0b9705f75"
ku100_member="D1_HRIR_SOFA/D1_48K_24bit_256tap_FIR_SOFA.sofa"
ku100_file="D1_48K_24bit_256tap_FIR_SOFA.sofa"
ku100_sha256="9af7cb19531e52fb7ae8ec92621e6ab62b1d5fe584b3742be36699a0ddb0ccd4"
ku100_license_url="https://zenodo.org/api/records/12092466/files/LICENSE.txt/content"
ku100_license_sha256="49bbe9114e49214df2ccc324cb3ac8d1d1aa1c3a0947f94c286765e86647b32e"

uninstall=0
ku100=ask
for arg in "$@"; do
    case "$arg" in
        --uninstall) uninstall=1 ;;
        --ku100) ku100=yes ;;
        --no-ku100) ku100=no ;;
        *) echo "usage: $0 [--uninstall] [--ku100 | --no-ku100]" >&2; exit 2 ;;
    esac
done

if [[ $uninstall == 1 ]]; then
    systemctl --user disable --now podsd.service 2>/dev/null || true
    rm -f "$bin/podsd" "$bin/podsctl" "$units/podsd.service" "$dbus/io.github.madeitdisfar.Podsd.service"
    rm -f "$hrtf/$ku100_file" "$hrtf/KU100-LICENSE.txt"
    rmdir "$hrtf" 2>/dev/null || true
    systemctl --user daemon-reload
    echo "podsd removed"
    exit 0
fi

sha256_ok() { # sha256, file
    echo "$1  $2" | sha256sum --check --status
}

if [[ -f "$hrtf/$ku100_file" ]] && sha256_ok "$ku100_sha256" "$hrtf/$ku100_file"; then
    ku100=installed
elif [[ $ku100 == ask ]]; then
    if [[ -t 0 ]]; then
        read -r -p "Download the KU100 head model for spatial audio (38 MB from zenodo.org, Apache-2.0)? [y/N] " reply
        [[ $reply == [yY]* ]] && ku100=yes || ku100=no
    else
        ku100=no
        echo "Not asking about the KU100 head model (no terminal); --ku100 downloads it"
    fi
fi

# Downloads and checks the KU100 into $hrtf. 0: installed or skipped; 1: a
# file wasn't what it should be (nothing installed)
install_ku100() {
    for tool in curl unzip sha256sum; do
        if ! command -v "$tool" >/dev/null; then
            echo "The KU100 needs $tool; not downloaded (spatial audio uses KEMAR)"
            return 0
        fi
    done
    local tmp
    tmp=$(mktemp -d)
    fetch() { # url, file
        curl --proto '=https' --proto-redir '=https' --tlsv1.2 --fail --silent --show-error \
            --location --max-filesize 50000000 --output "$2" "$1"
    }
    echo "Downloading the KU100 head model..."
    if ! fetch "$ku100_zip_url" "$tmp/ku100.zip" || ! fetch "$ku100_license_url" "$tmp/LICENSE.txt"; then
        rm -rf "$tmp"
        echo "The download failed; spatial audio uses KEMAR (run ./install.sh --ku100 again later)"
        return 0
    fi
    if ! sha256_ok "$ku100_zip_sha256" "$tmp/ku100.zip" || ! sha256_ok "$ku100_license_sha256" "$tmp/LICENSE.txt"; then
        rm -rf "$tmp"
        echo "The KU100 download isn't the expected file (checksum mismatch); deleted, nothing installed" >&2
        return 1
    fi
    # Only that one file, written where we choose: nothing in the zip picks a path
    if ! unzip -p "$tmp/ku100.zip" "$ku100_member" > "$tmp/$ku100_file" \
        || ! sha256_ok "$ku100_sha256" "$tmp/$ku100_file"; then
        rm -rf "$tmp"
        echo "The KU100 file in the zip isn't the expected one (checksum mismatch); deleted, nothing installed" >&2
        return 1
    fi
    install -Dm644 "$tmp/$ku100_file" "$hrtf/$ku100_file"
    install -Dm644 "$tmp/LICENSE.txt" "$hrtf/KU100-LICENSE.txt"
    rm -rf "$tmp"
    echo "KU100 head model installed in $hrtf"
}

cargo build --release
install -Dm755 target/release/podsd "$bin/podsd"
install -Dm755 target/release/podsctl "$bin/podsctl"
install -Dm644 dist/podsd.service "$units/podsd.service"
install -Dm644 dist/io.github.madeitdisfar.Podsd.service "$dbus/io.github.madeitdisfar.Podsd.service"
# Before podsd restarts, so it picks the head model up
ku100_failed=0
if [[ $ku100 == yes ]]; then
    install_ku100 || ku100_failed=1
fi
systemctl --user daemon-reload
systemctl --user enable podsd.service
systemctl --user restart podsd.service
# A `podsctl watch` started before this keeps running the old binary, which
# may not know newer signals. Stop those: clients restart it on exit (as
# examples/quickshell/Pods.qml does).
for pid in $(pgrep -f "podsctl watch" || true); do
    if [[ "$(readlink "/proc/$pid/exe" 2>/dev/null)" == *"(deleted)" ]]; then
        kill "$pid" && echo "restarting an old podsctl watch ($pid)"
    fi
done
# BlueZ's mpris-proxy tells the AirPods what's playing here. Without it they
# only ever send "play", so a double or triple press can't skip tracks.
if systemctl --user cat mpris-proxy.service >/dev/null 2>&1; then
    systemctl --user enable --now mpris-proxy.service
else
    echo "mpris-proxy (bluez-utils) not found: double / triple press won't skip tracks"
fi
echo "podsd installed and running: podsctl status"
exit "$ku100_failed"
