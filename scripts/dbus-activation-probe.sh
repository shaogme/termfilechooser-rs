#!/usr/bin/env bash
set -euo pipefail

service_name="${1:?usage: dbus-activation-probe.sh BUS_NAME}"

dbus-send --session --print-reply --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.StartServiceByName \
    string:"$service_name" uint32:0
owner_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.GetNameOwner \
    string:"$service_name")"
owner="$(printf '%s\n' "$owner_reply" | awk -F '"' '/string/ { print $2; exit }')"
[[ "$owner" =~ ^:[0-9]+\.[0-9]+$ ]]
pid_reply="$(dbus-send --session --print-reply --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.GetConnectionUnixProcessID \
    string:"$owner")"
service_pid="$(printf '%s\n' "$pid_reply" | awk '$1 == "uint32" { print $2; exit }')"
[[ "$service_pid" =~ ^[0-9]+$ ]]
open_reply="$(gdbus call --session --dest="$service_name" \
    --object-path=/org/freedesktop/portal/desktop \
    --method=org.freedesktop.impl.portal.FileChooser.OpenFile \
    "'/org/freedesktop/portal/desktop/request/acceptance/open'" \
    "'acceptance.test'" "''" "'Open'" '{}')"
save_reply="$(gdbus call --session --dest="$service_name" \
    --object-path=/org/freedesktop/portal/desktop \
    --method=org.freedesktop.impl.portal.FileChooser.SaveFile \
    "'/org/freedesktop/portal/desktop/request/acceptance/save'" \
    "'acceptance.test'" "''" "'Save'" '{}')"
[[ "$open_reply" == *"uint32 2"* && "$open_reply" == *"{}"* ]]
[[ "$save_reply" == *"uint32 2"* && "$save_reply" == *"{}"* ]]
printf 'D-Bus activation passed: %s owner=%s pid=%s\n' "$service_name" "$owner" "$service_pid"
printf '%s\n' 'FileChooser OpenFile and SaveFile methods returned error responses with empty results'
kill -TERM "$service_pid"
