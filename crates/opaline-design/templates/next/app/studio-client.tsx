"use client";

// The studio hook must install on the CLIENT (window only exists there);
// a zero-render component is the App Router idiom for exactly that.
import { useEffect } from "react";
import { installStudioHook } from "../src/lib/studio";

export default function StudioHook({ systemId }: { systemId: string }) {
  useEffect(() => installStudioHook(systemId), [systemId]);
  return null;
}
