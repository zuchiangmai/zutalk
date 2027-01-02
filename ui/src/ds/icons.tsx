import {
  IconActivity,
  IconAdjustmentsHorizontal,
  IconAlertTriangle,
  IconArchive,
  IconArrowBackUp,
  IconArrowRight,
  IconArrowUp,
  IconArrowUpRight,
  IconBook2,
  IconBooks,
  IconBroadcast,
  IconCheck,
  IconChevronDown,
  IconChevronLeft,
  IconChevronRight,
  IconCircleArrowUp,
  IconCopy,
  IconDeviceDesktop,
  IconDots,
  IconDownload,
  IconEyeOff,
  IconCloudUpload,
  IconFileArrowRight,
  IconFileMusic,
  IconFileText,
  IconFlag,
  IconFolder,
  IconFolderOpen,
  IconGripVertical,
  IconInfoCircle,
  IconKey,
  IconLanguage,
  IconLayoutSidebarLeftCollapse,
  IconLayoutSidebarLeftExpand,
  IconLock,
  IconMapPin,
  IconMaximize,
  IconMessageDots,
  IconMessageExclamation,
  IconMicrophone,
  IconMicrophoneOff,
  IconMinimize,
  IconMinus,
  IconMoon,
  IconNotes,
  IconPin,
  IconPinOff,
  IconPlayerPause,
  IconPlayerPlay,
  IconPlayerStop,
  IconPlus,
  IconQrcode,
  IconRefresh,
  IconSearch,
  IconSettings,
  IconSparkles,
  IconSubtitles,
  IconSubtitlesOff,
  IconSun,
  IconTextDecrease,
  IconTextIncrease,
  IconTextSize,
  IconTrash,
  IconUser,
  IconUsers,
  IconWaveform,
  IconX,
} from '@tabler/icons-react';
import openrouterMark from './models/openrouter.svg';
import qwenMark from './models/qwen.svg';
import sonioxMark from './models/soniox.svg';

const icons = {
  'lock': IconLock,
  'plus': IconPlus,
  'search': IconSearch,
  'settings': IconSettings,
  'mic': IconMicrophone,
  'mic-off': IconMicrophoneOff,
  'chevron-down': IconChevronDown,
  'chevron-left': IconChevronLeft,
  'chevron-right': IconChevronRight,
  'x': IconX,
  'cloud-upload': IconCloudUpload,
  'download': IconDownload,
  'broadcast': IconBroadcast,
  'users': IconUsers,
  'eye-off': IconEyeOff,
  'qrcode': IconQrcode,
  'maximize': IconMaximize,
  'notes': IconNotes,
  'captions': IconSubtitles,
  'captions-off': IconSubtitlesOff,
  'captions-wait': IconMessageDots,
  'captions-alert': IconMessageExclamation,
  'more': IconDots,
  'flag': IconFlag,
  'stop': IconPlayerStop,
  'pause': IconPlayerPause,
  'play': IconPlayerPlay,
  'undo': IconArrowBackUp,
  'trash': IconTrash,
  'waveform': IconWaveform,
  'arrow-up': IconArrowUp,
  'arrow-up-right': IconArrowUpRight,
  'archive': IconArchive,
  'info': IconInfoCircle,
  'activity': IconActivity,
  'refresh': IconRefresh,
  'folder': IconFolder,
  'sun': IconSun,
  'moon': IconMoon,
  'check': IconCheck,
  'copy': IconCopy,
  'book': IconBooks,
  'file-text': IconFileText,
  'arrow-right': IconArrowRight,
  'sparkles': IconSparkles,
  'pin': IconPin,
  'pin-off': IconPinOff,
  'minimize': IconMinimize,
  'minus': IconMinus,
  'grip': IconGripVertical,
  'user': IconUser,
  'location': IconMapPin,
  'import-audio': IconFileMusic,
  'import-file': IconFolderOpen,
  'export': IconFileArrowRight,
  'language': IconLanguage,
  'sliders': IconAdjustmentsHorizontal,
  'guide': IconBook2,
  'alert': IconAlertTriangle,
  'update': IconCircleArrowUp,
  'key': IconKey,
  'monitor': IconDeviceDesktop,
  'text-size': IconTextSize,
  'text-smaller': IconTextDecrease,
  'text-larger': IconTextIncrease,
  'sidebar-collapse': IconLayoutSidebarLeftCollapse,
  'sidebar-expand': IconLayoutSidebarLeftExpand,
} as const;

export type IconName = keyof typeof icons;

export type IconProps = {
  name: IconName;
  size?: 's' | 'm' | 'lg';
  filled?: boolean;
  label?: string;
  className?: string;
};

export function Icon({ name, size = 'm', filled = false, label, className = '' }: IconProps) {
  const cls = ['i', size === 's' ? 's' : size === 'lg' ? 'lg' : '', filled ? 'fill' : '', className]
    .filter(Boolean)
    .join(' ');
  const Glyph = icons[name];
  return (
    <Glyph
      className={cls}
      stroke={1.75}
      role={label ? 'img' : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : true}
    />
  );
}

const modelMarks = { qwen: qwenMark, openrouter: openrouterMark, soniox: sonioxMark } as const;

type ModelName = keyof typeof modelMarks;

const MODEL_MARK_PX = 20;

const MODEL_MARK_INLINE_PX = 16;

/** Square brand mark of a named model or provider, tinted with the surrounding text color. */
export function ModelMark({ model, inline = false }: { model: ModelName; inline?: boolean }) {
  const src = modelMarks[model];
  const px = inline ? MODEL_MARK_INLINE_PX : MODEL_MARK_PX;
  return (
    <span
      className="model-mark"
      data-model={model}
      aria-hidden="true"
      style={{
        display: 'inline-block',
        flex: 'none',
        width: px,
        height: px,
        background: 'currentColor',
        mask: `url("${src}") center / contain no-repeat`,
        WebkitMask: `url("${src}") center / contain no-repeat`,
      }}
    />
  );
}
