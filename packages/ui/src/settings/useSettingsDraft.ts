import { useEffect, useRef, useState } from "react";

function sameSettingsValues<T extends object>(left: T, right: T): boolean {
  const keys = Object.keys(left) as (keyof T)[];
  return keys.length === Object.keys(right).length
    && keys.every((key) => Object.is(left[key], right[key]));
}

export function useSettingsDraft<T extends object>(saved: T) {
  const [draft, setDraft] = useState(saved);
  const previousSaved = useRef(saved);

  useEffect(() => {
    const previous = previousSaved.current;
    previousSaved.current = saved;
    setDraft((current) => sameSettingsValues(current, previous) ? saved : current);
  }, [saved]);

  return { draft, setDraft, changed: !sameSettingsValues(draft, saved) };
}
