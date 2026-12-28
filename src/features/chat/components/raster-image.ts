/** Raster data URLs a reply may inline. SVG is left out on purpose. */
export const SAFE_DATA_IMAGE_URL = /^data:image\/(?:apng|avif|bmp|gif|jpeg|png|webp|x-icon);base64,/i;

// Match the image store's supported raster extensions. No path fallback.
const STORED_RASTER = /^ccgui-image:[a-f0-9]{64}\.(?:apng|avif|bmp|gif|jpg|png|webp|ico)$/;

export function toolImageSource(src: string): string | null {
  if (SAFE_DATA_IMAGE_URL.test(src)) return src.replace(/^data:/i, "data:");
  return src === "ccgui-image:unavailable" || STORED_RASTER.test(src) ? src : null;
}
