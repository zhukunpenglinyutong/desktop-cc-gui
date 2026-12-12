export const FOLD_SHAPES = ["slender", "pocket", "petal", "flower", "star", "heart", "cloud", "diamond", "shield"] as const;
export const EYES = ["neutral", "happy", "angry", "thinking", "shook", "curious", "wink", "sleepy", "sad", "worried", "skeptical", "focused", "excited", "calm", "shy", "confused"] as const;

export type AvatarConfig = {
  family: "blob" | "fold" | "alien" | "mascot";
  foldShape: typeof FOLD_SHAPES[number];
  foldDirection: "left" | "right";
  foldDepth: number;
  mascotBuild: "egg" | "tall" | "round";
  mascotOutfit: "plain" | "painter" | "professional";
  mascotActivity: "present" | "listening" | "thinking" | "working" | "celebrating";
  mascotFinish: "clay" | "rubber";
  alienShape: "classic" | "round" | "long";
  shape: "pebble" | "circle" | "squircle" | "triangle" | "flower" | "diamond";
  material: "mist" | "ribbons" | "prism" | "solid";
  eyes: typeof EYES[number];
  face: boolean;
  idle: boolean;
  lightEyes: boolean;
  hue: number;
  /** Optional custom front-surface lightness; preset paper colors default to 76. */
  lightness?: number;
  spread: number;
  saturation: number;
  grain: number;
  complexity: number;
  eyeSize: number;
  eyeGap: number;
  eyeTilt: number;
  gaze: number;
  lookAt: "wander" | "top-left" | "top" | "top-right" | "left" | "center" | "right" | "bottom-left" | "bottom" | "bottom-right";
  expression: number;
  motion: number;
  duration: number;
  seed: number;
};

/** Only the paper avatar is configurable in the bot editor. Stored and
 * legacy values are normalized by features/bots/bot-avatar-model. */
export const FOLD_CONFIG: AvatarConfig = {
  mascotBuild: "egg", mascotOutfit: "plain", mascotActivity: "present", mascotFinish: "clay",
  foldShape: "slender", foldDirection: "right", foldDepth: 15,
  family: "fold", alienShape: "classic",
  shape: "pebble", material: "solid", eyes: "neutral", face: true, idle: false, lightEyes: false,
  hue: 14, spread: 14, saturation: 86, grain: 18, complexity: 5,
  eyeSize: 23, eyeGap: 42, eyeTilt: 0, gaze: 68, lookAt: "wander", expression: 85, motion: 28, duration: 8, seed: 17,
};
