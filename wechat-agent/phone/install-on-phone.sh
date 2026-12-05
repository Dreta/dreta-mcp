#!/system/bin/sh
# Run as root on the phone by install.sh, after it pushed the files to $TMP. Puts them in
# place with root-only permissions and restarts the agent.
set -e

TMP=/data/local/tmp/dreta-wechat-install
DIR=/data/adb/dreta-wechat
BOOT=/data/adb/service.d/dreta-wechat.sh

mkdir -p "$DIR" /data/adb/service.d
chown root:root "$DIR"
chmod 700 "$DIR"

# Copy by contents rather than moving, so the files take /data/adb's own SELinux label instead
# of the temporary folder's. A new file renamed over the old one also works while it's running.
cat "$TMP/wechat-agent" > "$DIR/wechat-agent.new"
chown root:root "$DIR/wechat-agent.new"
chmod 700 "$DIR/wechat-agent.new"
mv -f "$DIR/wechat-agent.new" "$DIR/wechat-agent"

cat "$TMP/dreta-wechat.sh" > "$BOOT.new"
chown root:root "$BOOT.new"
chmod 755 "$BOOT.new"
mv -f "$BOOT.new" "$BOOT"

rm -rf "$TMP"

# Stop the old boot loop and agent, then start the new ones now instead of at the next boot.
pkill -f dreta-wechat.sh 2>/dev/null || true
pkill -f "wechat-agent run" 2>/dev/null || true
sleep 1
setsid sh "$BOOT" < /dev/null > /dev/null 2>&1

echo "Installed $("$DIR/wechat-agent" version) in $DIR."
if [ -f "$DIR/config.toml" ]; then
  echo "It is running with the saved settings. Its log: $DIR/agent.log"
else
  echo "It has no settings yet. Run setup next:"
  echo "  adb shell -t su -c $DIR/wechat-agent setup"
fi
