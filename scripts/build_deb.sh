#!/bin/sh
set -eu
umask 022

if [ "$#" -ne 5 ]; then
    echo "usage: $0 <hbbs|hbbr|utils|agent> <binary> <amd64|arm64> <debian-version> <output-dir>" >&2
    exit 64
fi

component="$1"
binary="$2"
architecture="$3"
version="$4"
output_dir="$5"

case "$component" in
    hbbs)
        package="rustdesk-server-starry-hbbs"
        installed_binary="hbbs"
        description="RustDesk HBBS with the Starry overlay"
        details="Official RustDesk Server HBBS with Starry Geo Relay selection, Secure TCP, and optional WebSocket Signal."
        ;;
    hbbr)
        package="rustdesk-server-starry-hbbr"
        installed_binary="hbbr"
        description="Starry HBBR with authenticated telemetry"
        details="Mixed transport RustDesk Server HBBR built from the same pinned upstream revision as the Starry HBBS release."
        ;;
    utils)
        package="rustdesk-server-starry-utils"
        installed_binary="rustdesk-utils"
        description="Starry identity and diagnostic utilities"
        details="RustDesk Server utilities with persistent identity checks built from the same pinned upstream revision as the Starry HBBS release."
        ;;
    agent)
        package="rustdesk-server-starry-control-agent"
        installed_binary="starry-control-agent"
        description="Least-privilege Starry Control Agent"
        details="Versioned mTLS and scoped service-JWT management API for one local Starry HBBS instance, including atomic configuration transactions."
        ;;
    *)
        echo "unsupported component: $component" >&2
        exit 64
        ;;
esac

case "$architecture" in
    amd64|arm64) ;;
    *)
        echo "unsupported Debian architecture: $architecture" >&2
        exit 64
        ;;
esac

if [ ! -f "$binary" ] || [ -L "$binary" ]; then
    echo "binary not found: $binary" >&2
    exit 66
fi

if ! dpkg --validate-version "$version" >/dev/null 2>&1; then
    echo "invalid Debian version: $version" >&2
    exit 64
fi

repo_root="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
build_root="$(mktemp -d)"
output_stage=
cleanup() {
    rm -rf -- "$build_root"
    if [ -n "$output_stage" ]; then
        rm -rf -- "$output_stage"
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

package_root="$build_root/$package"
mkdir -p "$package_root/DEBIAN" "$package_root/usr/bin" "$output_dir"
install -m 0755 "$binary" "$package_root/usr/bin/$installed_binary"
doc="$package_root/usr/share/doc/$package"
mkdir -p "$doc"
install -m 0644 "$repo_root/LICENSE" "$doc/copyright"
install -m 0644 "$repo_root/Starry-Cargo.txt" "$doc/Starry-Cargo.txt"
# A minimal dpkg configuration may retain only copyright in this directory.
{
    printf '\n--- Starry-Cargo.txt ---\n\n'
    cat "$doc/Starry-Cargo.txt"
} >>"$doc/copyright"

# Infer shared-library requirements from the actual staged ELF files. A static
# musl build has no NEEDED entries; GNU builds must declare their minimum glibc
# and libgcc (and any other linked runtime) instead of relying on the build host.
# Cross/dynamic builds need matching dpkg-shlibdeps library metadata and fail
# closed when it is unavailable; no guessed dependency versions are emitted.
runtime_dependencies=""
maintainer_dependencies=""
if [ "$component" != utils ]; then
    maintainer_dependencies=", python3-minimal"
fi
dynamic_binary=false
for staged_binary in "$package_root"/usr/bin/*; do
    dynamic_section="$(readelf -d "$staged_binary")"
    case "$dynamic_section" in *'(NEEDED)'*) dynamic_binary=true ;; esac
done
if [ "$dynamic_binary" = true ]; then
    mkdir -p "$build_root/debian"
    cat > "$build_root/debian/control" <<EOF
Source: rustdesk-server-starry
Section: net
Priority: optional
Maintainer: rustdesk-server-starry maintainers

Package: $package
Architecture: $architecture
Description: $description
 $details
EOF
    runtime_fields="$(cd "$build_root" && dpkg-shlibdeps -O -e"$package_root/usr/bin/$installed_binary")"
    case "$runtime_fields" in
        shlibs:Depends=?*) runtime_dependencies=", ${runtime_fields#shlibs:Depends=}" ;;
        *) echo "cannot determine runtime library dependencies" >&2; exit 65 ;;
    esac
fi

cat > "$package_root/DEBIAN/control" <<EOF
Package: $package
Version: $version
Section: net
Priority: optional
Architecture: $architecture
Maintainer: rustdesk-server-starry maintainers
Depends: ca-certificates, adduser$maintainer_dependencies$runtime_dependencies
Homepage: https://github.com/q1ngyang/rustdesk-server-starry
Description: $description
 $details
EOF

if [ "$component" = "hbbs" ] || [ "$component" = "hbbr" ] || [ "$component" = "agent" ]; then
    if [ "$component" = "agent" ]; then
        service="rustdesk-server-starry-control-agent"
    else
        service="rustdesk-server-starry-$component"
    fi
    mkdir -p "$package_root/lib/systemd/system"
    install -m 0644 \
        "$repo_root/packaging/systemd/$service.service" \
        "$package_root/lib/systemd/system/$service.service"

    cat > "$package_root/DEBIAN/postinst" <<EOF
#!/bin/sh
set -e
if ! getent group rustdesk-starry >/dev/null 2>&1; then
    addgroup --system rustdesk-starry
fi
if ! getent passwd rustdesk-starry >/dev/null 2>&1; then
    adduser --system --ingroup rustdesk-starry --home /var/lib/rustdesk-server-starry \
        --no-create-home --disabled-password rustdesk-starry
fi
EOF
    # The code is embedded in dpkg-owned metadata, never imported from a
    # service-writable directory. Isolated Python ignores cwd/PYTHONPATH.
    printf "/usr/bin/python3 -I - '%s' <<'STARRY_STATE_PY'\n" "$component" >> "$package_root/DEBIAN/postinst"
    cat "$repo_root/packaging/systemd/prepare-state.py" >> "$package_root/DEBIAN/postinst"
    cat >> "$package_root/DEBIAN/postinst" <<'EOF'
STARRY_STATE_PY
EOF
    cat >> "$package_root/DEBIAN/postinst" <<EOF
service='$service'
component='$component'
EOF
    cat "$repo_root/packaging/systemd/service-intent.sh" >> "$package_root/DEBIAN/postinst"
    cat >> "$package_root/DEBIAN/postinst" <<'EOF'
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
    if [ "${1:-}" = configure ]; then
        restore_or_initialize_intent "$@"
    fi
fi
exit 0
EOF
    chmod 0755 "$package_root/DEBIAN/postinst"

    cat > "$package_root/DEBIAN/prerm" <<EOF
#!/bin/sh
set -e
service='$service'
component='$component'
EOF
    cat "$repo_root/packaging/systemd/service-intent.sh" >> "$package_root/DEBIAN/prerm"
    cat >> "$package_root/DEBIAN/prerm" <<'EOF'
if [ "${1:-}" = remove ] && [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
    save_remove_intent
    systemctl stop "$service.service" || true
fi
exit 0
EOF
    chmod 0755 "$package_root/DEBIAN/prerm"

    cat > "$package_root/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
fi
exit 0
EOF
    chmod 0755 "$package_root/DEBIAN/postrm"
fi

if [ "$component" = "agent" ]; then
    mkdir -p "$package_root/etc/rustdesk-server-starry"
    install -m 0640 "$repo_root/config/control-agent.example.yaml" \
        "$package_root/etc/rustdesk-server-starry/control-agent.yaml"
    cat > "$package_root/DEBIAN/conffiles" <<'EOF'
/etc/rustdesk-server-starry/control-agent.yaml
EOF
fi

if [ "$component" = "hbbs" ]; then
    mkdir -p "$package_root/etc/rustdesk-server-starry/managed"
    : > "$package_root/etc/rustdesk-server-starry/managed/config.yaml"
    install -m 0644 "$repo_root/config/config.example.yaml" \
        "$package_root/etc/rustdesk-server-starry/config.example.yaml"
    cat > "$package_root/DEBIAN/conffiles" <<'EOF'
/etc/rustdesk-server-starry/managed/config.yaml
/etc/rustdesk-server-starry/config.example.yaml
EOF
fi

# Make repeated builds from identical binary/configuration inputs byte-for-byte
# reproducible.  dpkg-deb uses SOURCE_DATE_EPOCH for archive headers, while the
# explicit tree normalization covers data/control tar members.
find "$package_root" -exec touch -h -d '@0' {} +
# dpkg-deb truncates its output before it writes the payload. Keep both the
# first build and a replacement private until both archive members can be read.
output_stage="$(mktemp -d -- "$output_dir/.starry-deb.XXXXXXXX")"
filename="${package}_${version}_${architecture}.deb"
pending="$output_stage/$filename"
SOURCE_DATE_EPOCH=0 dpkg-deb --build --root-owner-group -Zgzip \
    "$package_root" "$pending"
dpkg-deb --info "$pending" >/dev/null
dpkg-deb --contents "$pending" >/dev/null
mv -T -- "$pending" "$output_dir/$filename"
