/** 统一 1.5px 线性 SVG 图标集（Apple Pro / CapCut 极简风格，零外部依赖） */
import type { SVGProps } from "react";

type IconProps = SVGProps<SVGSVGElement> & { size?: number };

const base = (size = 14, props: IconProps) => {
  const { size: _s, className, ...rest } = props;
  return {
    width: size,
    height: size,
    viewBox: "0 0 24 24",
    fill: "none",
    stroke: "currentColor",
    strokeWidth: 1.7,
    strokeLinecap: "round" as const,
    strokeLinejoin: "round" as const,
    "aria-hidden": true as const,
    className: className ? `oc-icon ${className}` : "oc-icon",
    ...rest,
  };
};

export const IconUndo = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M9 14 4 9l5-5" />
    <path d="M4 9h10.5a5.5 5.5 0 0 1 5.5 5.5a5.5 5.5 0 0 1-5.5 5.5H11" />
  </svg>
);

export const IconRedo = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m15 14 5-5-5-5" />
    <path d="M20 9H9.5A5.5 5.5 0 0 0 4 14.5A5.5 5.5 0 0 0 9.5 20H13" />
  </svg>
);

export const IconHistory = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M3 12a9 9 0 1 0 3-6.7" />
    <path d="M3 4v4h4" />
    <path d="M12 7.5V12l3 2" />
  </svg>
);

export const IconKeyboard = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="2" y="5" width="20" height="14" rx="2.5" />
    <path d="M6 9h.01M10 9h.01M14 9h.01M18 9h.01M6 13h.01M10 13h.01M14 13h.01M18 13h.01M8 16h8" />
  </svg>
);

export const IconSettings = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <circle cx="12" cy="12" r="3" />
    <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 0 1 0 4h-.09c-.66 0-1.25.4-1.51 1Z" />
  </svg>
);

export const IconExport = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M12 3v12" />
    <path d="m7 8 5-5 5 5" />
    <path d="M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4" />
  </svg>
);

export const IconMore = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <circle cx="5" cy="12" r="1.4" fill="currentColor" stroke="none" />
    <circle cx="12" cy="12" r="1.4" fill="currentColor" stroke="none" />
    <circle cx="19" cy="12" r="1.4" fill="currentColor" stroke="none" />
  </svg>
);

export const IconPlus = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M12 5v14M5 12h14" />
  </svg>
);

export const IconTrash = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M3 6h18" />
    <path d="M8 6V4a1 1 0 0 1 1-1h6a1 1 0 0 1 1 1v2" />
    <path d="M19 6v13a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6" />
  </svg>
);

export const IconPlay = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <polygon points="6,4 20,12 6,20" fill="currentColor" stroke="none" />
  </svg>
);

export const IconPause = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="6" y="4" width="4" height="16" rx="1" fill="currentColor" stroke="none" />
    <rect x="14" y="4" width="4" height="16" rx="1" fill="currentColor" stroke="none" />
  </svg>
);

export const IconSkipStart = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M6 5v14" />
    <polygon points="18,5 9,12 18,19" fill="currentColor" stroke="none" />
  </svg>
);

export const IconStepBack = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m15 18-6-6 6-6" />
  </svg>
);

export const IconStepForward = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m9 18 6-6-6-6" />
  </svg>
);

export const IconVolume = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M11 5 6 9H2v6h4l5 4V5Z" />
    <path d="M15.54 8.46a5 5 0 0 1 0 7.07" />
    <path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
  </svg>
);

export const IconVolumeMute = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M11 5 6 9H2v6h4l5 4V5Z" />
    <path d="m22 9-6 6M16 9l6 6" />
  </svg>
);

export const IconPointer = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m4 4 7.07 17 2.51-7.39L21 11.07 4 4Z" />
  </svg>
);

export const IconScissors = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <circle cx="6" cy="6" r="3" />
    <circle cx="6" cy="18" r="3" />
    <path d="M20 4 8.12 15.88M14.47 14.48 20 20M8.12 8.12 12 12" />
  </svg>
);

export const IconSplit = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M12 3v18" />
    <path d="M8 7H5a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h3" />
    <path d="M16 7h3a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2h-3" />
  </svg>
);

export const IconTrimLeft = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M4 5v14" />
    <path d="M20 7h-8a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h8" />
    <path d="m9 12-3-3m3 3-3 3" />
  </svg>
);

export const IconTrimRight = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M20 5v14" />
    <path d="M4 7h8a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H4" />
    <path d="m15 12 3-3m-3 3 3 3" />
  </svg>
);

export const IconEye = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <path d="M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6Z" />
    <circle cx="12" cy="12" r="2.6" />
  </svg>
);

export const IconEyeOff = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <path d="M9.88 9.88a3 3 0 1 0 4.24 4.24" />
    <path d="M10.73 5.08A10.4 10.4 0 0 1 12 5c6.5 0 10 7 10 7a13.2 13.2 0 0 1-1.67 2.68" />
    <path d="M6.61 6.61A13.5 13.5 0 0 0 2 12s3.5 7 10 7a9.7 9.7 0 0 0 5.39-1.61" />
    <path d="m2 2 20 20" />
  </svg>
);

export const IconLock = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <rect x="4" y="11" width="16" height="10" rx="2" />
    <path d="M8 11V7a4 4 0 0 1 8 0v4" />
  </svg>
);

export const IconMarker = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M12 3 20 12 12 21 4 12 12 3Z" />
  </svg>
);

export const IconMagnet = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m6 15-4-4 6.75-6.77a7.79 7.79 0 0 1 11 11L13 22l-4-4 6.39-6.36a2.14 2.14 0 0 0-3-3L6 15Z" />
    <path d="m5 8 4 4M12 15l4 4" />
  </svg>
);

export const IconLink = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" />
    <path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
  </svg>
);

export const IconSparkles = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="m12 3 1.9 5.8L20 10.7l-6.1 1.9L12 18.5l-1.9-5.9L4 10.7l6.1-1.9L12 3Z" />
    <path d="M19 3v3M20.5 4.5h-3" />
  </svg>
);

export const IconFit = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" />
  </svg>
);

export const IconGrid = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="3" y="3" width="7" height="7" rx="1.5" />
    <rect x="14" y="3" width="7" height="7" rx="1.5" />
    <rect x="3" y="14" width="7" height="7" rx="1.5" />
    <rect x="14" y="14" width="7" height="7" rx="1.5" />
  </svg>
);

export const IconList = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" />
  </svg>
);

export const IconType = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M4 7V5h16v2M9 19h6M12 5v14" />
  </svg>
);

export const IconUpload = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
    <path d="m17 8-5-5-5 5M12 3v12" />
  </svg>
);

export const IconFilm = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="3" y="4" width="18" height="16" rx="2" />
    <path d="M7 4v16M17 4v16M3 9h4M17 9h4M3 15h4M17 15h4" />
  </svg>
);

export const IconMusic = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M9 18V5l12-2v13" />
    <circle cx="6" cy="18" r="3" />
    <circle cx="18" cy="16" r="3" />
  </svg>
);

export const IconImage = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="3" y="4" width="18" height="16" rx="2" />
    <circle cx="8.5" cy="9.5" r="1.5" />
    <path d="m21 16-5-5L5 20" />
  </svg>
);

export const IconDucking = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <path d="M3 12h4l3-6 4 12 3-6h4" />
  </svg>
);

export const IconClose = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <path d="M18 6 6 18M6 6l12 12" />
  </svg>
);

export const IconCaptions = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <rect x="2" y="5" width="20" height="14" rx="2.5" />
    <path d="M6 12h5M13 12h5M6 15h8" />
  </svg>
);

export const IconFolder = (p: IconProps) => (
  <svg {...base(p.size ?? 14, p)}>
    <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7Z" />
  </svg>
);

export const IconChevronDown = (p: IconProps) => (
  <svg {...base(p.size ?? 12, p)}>
    <path d="m6 9 6 6 6-6" />
  </svg>
);

export const IconGpu = (p: IconProps) => (
  <svg {...base(p.size ?? 13, p)}>
    <rect x="4" y="4" width="16" height="16" rx="2.5" />
    <rect x="9" y="9" width="6" height="6" rx="1" />
    <path d="M9 2v2M15 2v2M9 20v2M15 20v2M2 9h2M2 15h2M20 9h2M20 15h2" />
  </svg>
);

export const IconBookOpen = (p: IconProps) => (
  <svg {...base(p.size ?? 15, p)}>
    <path d="M2 5.5A2.5 2.5 0 0 1 4.5 3H9a3 3 0 0 1 3 3v14a2.5 2.5 0 0 0-2.5-2.5H4.5A2.5 2.5 0 0 1 2 15V5.5Z" />
    <path d="M22 5.5A2.5 2.5 0 0 0 19.5 3H15a3 3 0 0 0-3 3v14a2.5 2.5 0 0 1 2.5-2.5h5A2.5 2.5 0 0 0 22 15V5.5Z" />
  </svg>
);
