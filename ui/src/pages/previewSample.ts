import { langName } from '../bus/words';

const PREVIEW_SAMPLE: Record<string, { old: string; tail: string }> = {
  en: { old: 'We set out at dawn.', tail: 'A boat glides by.' },
  zh: { old: '天刚亮，我们就出发了。', tail: '一艘小船缓缓驶过。' },
  ja: { old: '夜明けに出発した。', tail: '小舟がゆっくりと通る。' },
  th: { old: 'เราออกเดินทางตอนรุ่งเช้า', tail: 'เรือลำเล็กแล่นผ่านไป' },
  ko: { old: '새벽에 출발했어요.', tail: '작은 배가 지나가요.' },
  fr: { old: 'Nous partons à l’aube.', tail: 'Une barque passe.' },
  de: { old: 'Wir starten im Morgengrauen.', tail: 'Ein Boot gleitet vorbei.' },
  es: { old: 'Salimos al amanecer.', tail: 'Pasa una barca.' },
  ar: { old: 'انطلقنا عند الفجر.', tail: 'يمر قارب صغير.' },
};

export function previewFor(lang: string): { old: string; tail: string } {
  return PREVIEW_SAMPLE[lang.split('-')[0]] ?? { old: '', tail: langName(lang, lang) };
}
