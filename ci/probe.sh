# What the watch asks of this Plugin, and the cases it answers.
PLUGIN=com.yoke.hw-monitor
UNIT=hw-monitor
CASE=yoke-plugin-hw-monitor:the-watch.01
HISTORY=yoke-plugin-hw-monitor:the-watch.02

# std: yoke-plugin-hw-monitor:the-watch.01
probe() { # <instance>
  sleep 2
  local said; said="$(yoke unit show "$UNIT" --instance "$1" 2>&1)" || { echo "the unit cannot be read: $said"; return 1; }
  grep -qE '"state": *"Running"' <<<"$said" || { echo "the unit is not Running: $said"; return 1; }
}

# std: yoke-plugin-hw-monitor:the-watch.02
history() { # <instance>
  yoke plugin grant "$PLUGIN" query.hw.history.answer --instance "$1" > /dev/null || { echo "the grant was refused"; return 1; }
  yoke unit restart "$UNIT" --instance "$1" > /dev/null || { echo "the unit did not restart"; return 1; }
  sleep 5
  local said
  said="$(echo '{"stream":"hw.memory"}' | yoke unit ask "$UNIT" hw.history --input - --instance "$1" 2>&1)" || { echo "the history was refused: $said"; return 1; }
  grep -qE '"sequence": *[1-9]' <<<"$said" || { echo "the history states no sequence above zero: $said"; return 1; }
  grep -qE '"step_ms": *1000' <<<"$said" || { echo "the history states no step of 1000 ms: $said"; return 1; }
  for series in usage_percent available_bytes swap_used_bytes; do
    grep -qE "\"name\": *\"$series\"" <<<"$said" || { echo "the history has no series $series: $said"; return 1; }
  done
  grep -q '"value"' <<<"$said" || { echo "the history holds no reading: $said"; return 1; }
}
