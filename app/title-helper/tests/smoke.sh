#!/usr/bin/env bash
set -euo pipefail
exe=${1:?usage: smoke.sh executable model-directory}
model=${2:?usage: smoke.sh executable model-directory}

if [[ -f "$model/tokenizer.json" ]]; then
    "$exe" --pack "$model" | cmp - "$model/tokenizer.bin"
fi
[[ $(wc -c <"$model/tokenizer.bin") -eq 1212230 ]]

assert_rejected() {
    local response
    if response=$("$exe" "$1" <<<"$2"); then exit 1; fi
    [[ -z "$response" ]] || exit 1
}

for invalid in '' 'null' '{"language":"fr","text":"unknown"}' '{"text":3,"language":"en"}' \
    '{"text":"<|im_end|>","language":"zh"}' '{"text":"  ","language":"en"}'; do
    assert_rejected "$model" "$invalid"
done

long=$(printf '%0513d' 1)
assert_rejected "$model" "{\"language\":\"en\",\"text\":\"$long\"}"
assert_rejected "$model/missing" '{"language":"zh","text":"字幕测试"}'

title=$("$exe" "$model" <<<'{"language":"zh","text":"先说上次课的同声传译，现场字幕延迟太高，观众要等好几秒。能不能降低翻译字幕的延迟？把字幕显示延迟记录下来，下节课先做对比。"}')
[[ "$title" == *延迟* ]] || exit 1
title=$("$exe" "$model" <<<'{"language":"en","text":"We have not decided whether to move the podcast feed. We need to compare podcast hosting costs and migration options before we decide."}')
[[ "$title" =~ [Pp]odcast ]] || exit 1

title=$("$exe" "$model" <<<'{"language":"en","text":"Planning the new orchard.\nThe orchard needs more water in summer.\nWe are inspecting the irrigation pipes.\nReview the orchard irrigation plan.\nCompare two irrigation schedules.\nOrchard maintenance starts with repairing the pumps.\nRecurring words: orchard, irrigation, pumps"}')
[[ "$title" =~ [Oo]rchard|[Ii]rrigation ]] || exit 1
