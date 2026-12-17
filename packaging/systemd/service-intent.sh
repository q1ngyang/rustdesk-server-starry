# Included in package maintainer scripts, with service and component fixed by
# build_deb.sh. This is root-owned package metadata, never service-writable state.
intent_root=/var/lib/rustdesk-server-starry-package-state
intent_file="$intent_root/$service"

save_remove_intent() {
    install -d -o root -g root -m 0700 "$intent_root"
    enabled="$(systemctl is-enabled "$service.service" 2>/dev/null || :)"
    case "$enabled" in
        enabled|enabled-runtime|disabled|masked|masked-runtime) ;;
        *) enabled=unknown ;;
    esac
    active=inactive
    if systemctl is-active --quiet "$service.service"; then
        active=active
    fi
    # No shell source/eval of saved state. An interrupted write cannot become a
    # request to enable a service: postinst only accepts the literal states below.
    temporary="$(mktemp "$intent_root/.intent.XXXXXX")"
    printf '%s %s\n' "$enabled" "$active" > "$temporary"
    chmod 0600 "$temporary"
    mv -f "$temporary" "$intent_file.removed"
}

restore_or_initialize_intent() {
    install -d -o root -g root -m 0700 "$intent_root"
    if [ -f "$intent_file.removed" ]; then
        read -r enabled active < "$intent_file.removed"
        current="$(systemctl is-enabled "$service.service" 2>/dev/null || :)"
        # Removal retains the administrator's enable/mask links. Never unmask or
        # re-enable here, including changes an administrator made while removed.
        case "$current:$enabled:$active" in
            masked:*|masked-runtime:*) ;;
            *:enabled:active|*:enabled-runtime:active|*:disabled:active)
                systemctl start "$service.service" || true ;;
        esac
        rm -f "$intent_file.removed"
    elif [ ! -e "$intent_file.installed" ] && [ -z "${2:-}" ]; then
        # Only a genuinely first install gets the historical HBBS/HBBR default.
        # An Agent without its independent mTLS/JWT configuration stays stopped.
        if [ "$component" != agent ]; then
            systemctl enable --now "$service.service" || true
        fi
    fi
    : > "$intent_file.installed"
    chmod 0600 "$intent_file.installed"
    # Upgrades/reinstalls with an installed package do not restart writers.
    # Drain and explicitly restart to consume replacement executable bytes.
}
