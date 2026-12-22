/**
 * Rust names output devices by their Windows label; `setSinkId` wants the
 * browser's device id. This maps one to the other.
 */

export interface DeviceLike {
  deviceId: string;
  label: string;
  kind: string;
}

/** Chromium's aliases for the default and communications device. */
const ALIASES = new Set(['default', 'communications']);

function normalise(label: string): string {
  return label
    .replace(/^(default|communications)\s*-\s*/i, '')
    .trim()
    .toLowerCase();
}

/**
 * The sink id for a device label, or `null` for "use the default output".
 * Exact label first, then a contains-match either way (Windows and Chromium
 * sometimes differ in the bracketed driver suffix). The alias entries are only
 * a last resort, because they follow the default rather than the device.
 */
export function resolveSinkId(
  label: string | undefined | null,
  devices: readonly DeviceLike[],
): string | null {
  if (!label || label.trim() === '') return null;
  const wanted = normalise(label);
  const outputs = devices.filter((device) => device.kind === 'audiooutput' && device.label !== '');
  const real = outputs.filter((device) => !ALIASES.has(device.deviceId));
  const pick = (list: readonly DeviceLike[]): DeviceLike | undefined =>
    list.find((device) => normalise(device.label) === wanted) ??
    list.find((device) => {
      const have = normalise(device.label);
      return have.includes(wanted) || wanted.includes(have);
    });
  const found = pick(real) ?? pick(outputs.filter((device) => ALIASES.has(device.deviceId)));
  return found ? found.deviceId : null;
}
