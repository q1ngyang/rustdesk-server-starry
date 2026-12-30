#!/bin/sh
# Exercise real dpkg-deb writes against the same binaries as the release job.
set -eu

if [ "$#" -ne 5 ]; then
    echo "usage: $0 <arch> <release-tag> <deb-version> <linux-dir> <deb-dir>" >&2
    exit 64
fi
arch=$1
tag=$2
version=$3
input=$4
packages=$5
builder="$(dirname -- "$0")/build_deb.sh"
repo_root="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir "$work/tools" "$work/first" "$work/rebuild"
REAL_DPKG_DEB=$(command -v dpkg-deb)
export REAL_DPKG_DEB
cat > "$work/tools/dpkg-deb" <<'EOF'
#!/bin/sh
set -eu
if [ "$1" != --build ]; then
    exec "$REAL_DPKG_DEB" "$@"
fi
for last do :; done
case "$last" in "$OUT"/*) ;; *) exit 1 ;; esac
case "$FAULT" in
    limit)
        ulimit -c 0
        ulimit -f 16
        echo started > "$MARK"
        exec "$REAL_DPKG_DEB" "$@"
        ;;
    corrupt)
        "$REAL_DPKG_DEB" "$@"
        # Lose the data member after a successful write. The metadata can
        # still be inspected, so checking --info by itself would miss this.
        truncate -s 16384 "$last"
        "$REAL_DPKG_DEB" --info "$last" >/dev/null
        echo truncated > "$MARK"
        ;;
esac
EOF
chmod 755 "$work/tools/dpkg-deb"

for component in hbbs hbbr utils agent; do
    package="rustdesk-server-starry-$component"
    case "$component" in
        agent) package="rustdesk-server-starry-control-agent"; exe=starry-control-agent ;;
        utils) exe=rustdesk-utils ;;
        *) exe=$component ;;
    esac
    bin="$input/$exe-$tag-linux-$arch"
    file="${package}_${version}_${arch}.deb"
    reference="$packages/$file"
    dpkg-deb --contents "$reference" >/dev/null
    dpkg-deb --extract "$reference" "$work/$component"
    doc="$work/$component/usr/share/doc/$package"
    # Minimal Debian images can keep copyright as the only documentation file.
    {
        cat "$repo_root/LICENSE"
        printf '\n--- Starry-Cargo.txt ---\n\n'
        cat "$repo_root/Starry-Cargo.txt"
    } >"$work/expected-copyright"
    cmp "$work/expected-copyright" "$doc/copyright"
    cmp "$repo_root/Starry-Cargo.txt" "$doc/Starry-Cargo.txt"
    cp -- "$reference" "$work/rebuild/$file"
    for fault in limit corrupt; do
        for phase in first rebuild; do
            out="$work/$phase"
            marker="$work/$component-$fault-$phase"
            if OUT="$out" MARK="$marker" FAULT="$fault" PATH="$work/tools:$PATH" \
                sh "$builder" "$component" "$bin" "$arch" "$version" "$out" > "$work/report" 2>&1; then
                echo "accepted $component: $phase $fault" >&2
                exit 1
            fi
            if ! test -s "$marker" ||
                test -n "$(find "$work/first" -mindepth 1 -print -quit)" ||
                ! cmp "$reference" "$work/rebuild/$file" ||
                test -n "$(find "$work/rebuild" -mindepth 1 ! -name "$file" -print -quit)"; then
                echo "$component $phase $fault failed the archive preservation check" >&2
                cat "$work/report" >&2
                exit 1
            fi
        done
    done
    sh "$builder" "$component" "$bin" "$arch" "$version" "$work/rebuild" >/dev/null
    cmp "$reference" "$work/rebuild/$file"
    rm -- "$work/rebuild/$file"
    echo "$component: interrupted and truncated writes rejected, replacement reproducible"
done
