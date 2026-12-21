#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
exe=${1:?usage: benchmark.sh executable model-directory [iterations]}
model=${2:?usage: benchmark.sh executable model-directory [iterations]}
runs=${3:-30}
[[ "$runs" =~ ^[1-9][0-9]{0,2}$ && -x "$exe" && -d "$model" ]] || exit 2

samples=(
  '{"language":"zh","text":"现场字幕延迟太高，观众要等好几秒。能不能降低翻译字幕的延迟？把字幕显示延迟记录下来，下节课先做对比。"}'
  '{"language":"en","text":"We have not decided whether to move the podcast feed. We need to compare podcast hosting costs and migration options before we decide."}'
  '{"language":"zh","text":"今天讨论 Workshop 的场地。两家都能提供投影仪，第二家的网络比较稳定。大家希望先去两个场地做一次 Wi-Fi 和投影测试，再确定活动地点。"}'
)
for ((i=0; i<runs; i++)); do
  sample=${samples[i % ${#samples[@]}]}
  if ! timing=$({ /usr/bin/time -l "$exe" "$model" <<<"$sample" >/dev/null; } 2>&1); then
    echo "Inference failed at run $((i + 1))." >&2
    exit 1
  fi
  awk -v run="$((i + 1))" '
    $2 == "real" { elapsed = $1 * 1000; cpu = ($3 + $5) * 1000 }
    /peak memory footprint/ { peak = $1 / 1048576 }
    END {
      if (!peak || !elapsed) exit 1
      printf "%d %d %.1f %d\n", elapsed, run, peak, cpu
    }' <<<"$timing"
done | sort -n | awk -v expected="$runs" '
  { wall[NR]=$1; if ($2==1) first=$1; if ($3>peak) peak=$3; cpu+=$4 }
  END {
    if (NR != expected) exit 1
    printf "n=%d  first=%d ms  median=%.0f ms  p95=%d ms  max=%d ms\n", NR, first,
      (wall[int((NR+1)/2)]+wall[int((NR+2)/2)])/2, wall[int((95*NR+99)/100)], wall[NR]
    printf "max footprint=%.1f MiB  mean CPU time=%.0f ms\n", peak, cpu/NR
  }'
