/** Changes to one image, in the form the backend applies: rotate → flip → crop → resize → border. */
export interface Edit {
  /** Clockwise quarter turns in degrees: 0, 90, 180 or 270. */
  rotate: number;
  flip_h: boolean;
  flip_v: boolean;
  /** Area to keep as fractions (x, y, width, height) of the rotated and flipped image. */
  crop: [number, number, number, number] | null;
  resize: { mode: "none" } | { mode: "long" | "percent"; value: number };
  border: number;
  border_color: [number, number, number];
}

export const NO_EDIT: Edit = {
  rotate: 0, flip_h: false, flip_v: false, crop: null, resize: { mode: "none" }, border: 0, border_color: [255, 255, 255],
};

/** Canvas limits of the preview; the saved file is always rendered at full size by the backend. */
const PREVIEW_SIDE = 8192;
const PREVIEW_PIXELS = 32e6;

/** Whether the edit does more than turn the image, which people also do just to look at it. */
export function altersPicture(e: Edit): boolean {
  return e.flip_h || e.flip_v || !!e.crop || e.resize.mode !== "none" || e.border > 0;
}

/** Adds a quarter turn after everything else in the edit. */
export function turn(e: Edit, clockwise: boolean): Edit {
  // Flips are applied after the rotation, so with one flip set the stored turn goes the other way.
  const stored = clockwise !== (e.flip_h !== e.flip_v) ? 90 : 270;
  let crop = e.crop;
  if (crop) {
    const [x, y, w, h] = crop;
    crop = clockwise ? [1 - y - h, x, h, w] : [y, 1 - x - w, h, w];
  }
  return { ...e, rotate: (e.rotate + stored) % 360, crop };
}

/** Pixel size after crop and resize, before the border, of an image `w` × `h` in size. */
export function outputSize(w: number, h: number, e: Edit): { w: number; h: number } {
  const [W, H] = e.rotate % 180 ? [h, w] : [w, h];
  const cw = Math.max(1, Math.round(W * (e.crop?.[2] ?? 1)));
  const ch = Math.max(1, Math.round(H * (e.crop?.[3] ?? 1)));
  const long = Math.max(cw, ch);
  let r = 1;
  if (e.resize.mode === "long" && long > e.resize.value) r = e.resize.value / long;
  if (e.resize.mode === "percent") r = e.resize.value / 100;
  return { w: Math.max(1, Math.round(cw * r)), h: Math.max(1, Math.round(ch * r)) };
}

/** Draws the edited image into `canvas` and returns the size the saved file will have. */
export function renderEdit(img: HTMLImageElement, e: Edit, canvas: HTMLCanvasElement): { w: number; h: number } {
  const { naturalWidth: iw, naturalHeight: ih } = img;
  const inner = outputSize(iw, ih, e);
  const w = inner.w + e.border * 2;
  const h = inner.h + e.border * 2;
  // shortcut: very large results are previewed below full resolution, tile the canvas if 100% zoom must stay sharp.
  const k = Math.min(1, PREVIEW_SIDE / Math.max(w, h), Math.sqrt(PREVIEW_PIXELS / (w * h)));
  canvas.width = Math.max(1, Math.round(w * k));
  canvas.height = Math.max(1, Math.round(h * k));
  const ctx = canvas.getContext("2d")!;
  ctx.imageSmoothingQuality = "high";
  ctx.scale(canvas.width / w, canvas.height / h);
  if (e.border) {
    ctx.fillStyle = `rgb(${e.border_color.join(",")})`;
    ctx.fillRect(0, 0, w, h);
  }
  const [W, H] = e.rotate % 180 ? [ih, iw] : [iw, ih];
  const [cx, cy, cw, ch] = e.crop ?? [0, 0, 1, 1];
  ctx.beginPath();
  ctx.rect(e.border, e.border, inner.w, inner.h);
  ctx.clip();
  ctx.translate(e.border, e.border);
  ctx.scale(inner.w / (cw * W), inner.h / (ch * H));
  ctx.translate(W / 2 - cx * W, H / 2 - cy * H);
  ctx.scale(e.flip_h ? -1 : 1, e.flip_v ? -1 : 1);
  ctx.rotate((e.rotate * Math.PI) / 180);
  ctx.drawImage(img, -iw / 2, -ih / 2);
  return { w, h };
}
