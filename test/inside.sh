#!/bin/bash
# the sandboxed half of sandbox.sh
set -eu
export DATA=$LIBDISCORD_DATA_DIR CLIENT_LOG=/home/alice/discord.log
node /acorn/mock/src/main.ts --tls /tls --log /home/alice/traffic.ndjson &
until exec 3<>/dev/tcp/127.0.0.1/443; do sleep 0.1; done 2>/dev/null
exec 3>&-

# sign both accounts in, the way the client stores that
accounts=$(curl -s http://127.0.0.1:8099/accounts |
	node -e 'JSON.parse(fs.readFileSync(0)).filter((a) => ["me", "alt"].includes(a.label)).forEach((a) => console.log(a.id, a.label, a.token))')
printf check | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1
mkdir -p "$DATA" "$ACORN_HOME"
list=
while read -r user label token; do
	# an entry named just `<user ID>:token` would start a second client for the main account
	name="multi:$user:token"
	printf %s "$token" | secret-tool store --label="$name" application rust-keyring \
		service com.discord.libdiscord.storage.integrated target default username "$name"
	list+="${list:+,}{\"id\":\"$user\",\"username\":\"$label\",\"discriminator\":null,\"global_name\":null,\"avatar\":null}"
done <<< "$accounts"
echo "[$list]" > "$DATA/accounts.json"
read -r me _ <<< "$accounts"
echo "{\"desktop.main_account\":\"$me\"}" > "$DATA/device_prefs.json"
echo "{\"user_id\":\"$me\",\"server_time_ms\":$(date +%s%3N)}" > "$DATA/session.json"

# the client only describes its windows when something like a screen reader is there
busctl --user --address="$DBUS_SESSION_BUS_ADDRESS" set-property org.a11y.Bus /org/a11y/bus org.a11y.Status IsEnabled b true

backend=(--backend headless); if [ -n "${DESKTOP:-}" ]; then backend=(--backend wayland); export WAYLAND_DISPLAY=$DESKTOP; fi
display=(--expose-wayland); if [ -n "$X11" ]; then display=(); fi
preload=/libacorn.so
if [ -e /also.so ]; then
	if [ -n "${ALSO_FIRST:-}" ]; then preload=/also.so:$preload; else preload=$preload:/also.so; fi
fi
# keep gamescope alive when Phoenix exits during a restart
gamescope "${backend[@]}" "${display[@]}" -W 1280 -H 800 -- sh -c 'env "$@"; exec sleep infinity' sh \
	${X11:+-u WAYLAND_DISPLAY} LD_PRELOAD=$preload /phoenix/bin/discord-phoenix > "$CLIENT_LOG" 2>&1 &
# where gamescope takes key presses from tests
export LIBEI_SOCKET=gamescope-0-ei
case $TEST in
*' '*) bash -c "$TEST" ;;
*) node "/acorn/test/$TEST" ;;
esac || { status=$?; grep acorn "$CLIENT_LOG" | tail -n 40 || true; exit $status; }
