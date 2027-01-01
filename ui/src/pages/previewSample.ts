import { useEffect, useState } from 'react';
import { langName } from '../bus/words';

const examples: Record<string, string>[] = [
  {
    th: 'วันพุธหน้าเราจะส่งเวอร์ชันใหม่ให้ทุกคนลองใช้',
    ar: 'سنرسل النسخة الجديدة للجميع يوم الأربعاء المقبل لتجربتها.',
    zh: '我们下周三把新版本发给大家试用。',
    en: "We'll send the new version out for everyone to try next Wednesday.",
    ja: '来週の水曜日に新しいバージョンを皆さんにお届けします。',
    ko: '다음 주 수요일에 새 버전을 모두에게 보내 드리겠습니다.',
    es: 'El próximo miércoles enviaremos la nueva versión para que todos la prueben.',
    fr: 'Mercredi prochain, nous enverrons la nouvelle version à tout le monde pour essai.',
    de: 'Nächsten Mittwoch schicken wir allen die neue Version zum Ausprobieren.',
  },
  {
    th: 'เดี๋ยวฉันจะสรุปรายงานการประชุมให้',
    ar: 'سأكتب محضر الاجتماع لاحقًا.',
    zh: '会议纪要我稍后整理出来。',
    en: "I'll write up the meeting notes later.",
    ja: '議事録は後でまとめます。',
    ko: '회의록은 나중에 정리하겠습니다.',
    es: 'Más tarde redactaré el acta de la reunión.',
    fr: 'Je rédigerai le compte rendu de la réunion plus tard.',
    de: 'Das Protokoll der Besprechung schreibe ich später.',
  },

  {
    zh: '有问题随时在群里说。',
    en: 'If anything comes up, just say so in the group.',
    ja: '何かあればいつでもグループで言ってください。',
    ko: '궁금한 점은 언제든지 단체 채팅에 남겨 주세요.',
    es: 'Si surge alguna duda, coméntala en el grupo.',
    fr: 'En cas de problème, dites-le dans le groupe.',
    de: 'Meldet euch bei Fragen einfach in der Gruppe.',
    th: 'ถ้ามีปัญหา ถามในกลุ่มได้เลย',
    ar: 'إذا طرأت مشكلة، اطرحها في المجموعة.',
  },
];

export function previewFor(lang: string, index: number) {
  return (
    examples[((index % examples.length) + examples.length) % examples.length][lang.split('-')[0]] ??
    langName(lang, lang)
  );
}

const tickMs = 80;
const cycleTicks = 60;

/** A local demo clock. Never connected to a microphone, recorder or transcription session. */
export function usePreviewClock() {
  const [tick, advance] = useState(0);
  const [still, setStill] = useState(false);
  useEffect(() => {
    const motion = globalThis.matchMedia?.('(prefers-reduced-motion: reduce)');
    let timer: ReturnType<typeof setInterval> | undefined;
    const sync = () => {
      clearInterval(timer);
      setStill(Boolean(motion?.matches));
      if (motion?.matches || document.hidden) return;
      timer = setInterval(() => advance((n) => (n + 1) % (cycleTicks * examples.length)), tickMs);
    };
    sync();
    document.addEventListener('visibilitychange', sync);
    motion?.addEventListener?.('change', sync);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', sync);
      motion?.removeEventListener?.('change', sync);
    };
  }, []);
  return {
    sentence: Math.floor(tick / cycleTicks),
    frame: still ? cycleTicks - 1 : tick % cycleTicks,
    still,
  };
}

export function revealSample(text: string, fraction: number) {
  const chars = Array.from(text);
  return chars.slice(0, Math.max(0, Math.ceil(chars.length * fraction))).join('');
}
