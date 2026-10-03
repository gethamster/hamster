export const pinsStorageKey = "system-workspace-pins-v1";
export const pinKey = (pin) =>
  JSON.stringify([pin.section, pin.threadId, pin.id]);
export function decodePins(raw) {
  try {
    const pins = JSON.parse(raw);
    if (
      !Array.isArray(pins) ||
      pins.length > 200 ||
      !pins.every(
        (pin) =>
          pin &&
          [
            "Threads",
            "Prototypes",
            "Approvals",
            "Releases",
            "Artifacts",
          ].includes(pin.section) &&
          ["threadId", "id", "title"].every(
            (key) =>
              typeof pin[key] === "string" &&
              pin[key].trim().length > 0 &&
              pin[key].length <= 4000,
          ) &&
          (pin.section !== "Threads" || pin.id === pin.threadId),
      ) ||
      new Set(pins.map(pinKey)).size !== pins.length
    )
      return null;
    return pins.map(({ section, threadId, id, title }) => ({
      section,
      threadId,
      id,
      title,
    }));
  } catch {
    return null;
  }
}
export function togglePin(pins, target) {
  const next = pins.some((pin) => pinKey(pin) === pinKey(target))
    ? pins.filter((pin) => pinKey(pin) !== pinKey(target))
    : [...pins, target];
  if (!decodePins(JSON.stringify(next)))
    throw new Error(
      "Could not pin this item. The menu supports up to 200 pins.",
    );
  return next;
}
export function loadPins(storage) {
  try {
    const raw = storage.getItem(pinsStorageKey);
    const pins = raw === null ? [] : decodePins(raw);
    return { pins: pins || [], blocked: pins === null };
  } catch {
    return { pins: [], blocked: true };
  }
}
export function savePins(storage, pins) {
  try {
    const current = storage.getItem(pinsStorageKey);
    if (current !== null && decodePins(current) === null) return false;
    if (decodePins(JSON.stringify(pins)) === null) return false;
    storage.setItem(pinsStorageKey, JSON.stringify(pins));
    return true;
  } catch {
    return false;
  }
}
