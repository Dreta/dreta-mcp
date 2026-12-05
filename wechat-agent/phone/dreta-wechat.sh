#!/system/bin/sh
# Starts wechat-agent once Android has booted, and starts it again if it ever stops.
#
# install.sh puts this file in /data/adb/service.d/, where KernelSU runs every script as root
# at boot. It is also run by install.sh right after installing, so a reboot isn't needed.

DIR=/data/adb/dreta-wechat

(
  until [ "$(getprop sys.boot_completed)" = "1" ]; do sleep 5; done
  while true; do
    # Until wechat-agent setup has been run there is nothing to do.
    if [ -f "$DIR/config.toml" ]; then
      # The agent writes its own log. This only catches a crash message.
      "$DIR/wechat-agent" run >> "$DIR/agent.log" 2>&1
    fi
    sleep 30
  done
) &
