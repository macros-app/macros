"use client";

import { useEffect, useState } from "react";
import Link from "next/link";

function detectDesktopOS(): "macOS" | "Windows" | "Linux" | null {
  if (typeof navigator === "undefined") return null;
  const nav = navigator as Navigator & { userAgentData?: { platform?: string } };
  const plat = nav.userAgentData?.platform || navigator.platform || "";
  const ua = navigator.userAgent || "";
  const combined = `${plat} ${ua}`.toLowerCase();
  if (/iphone|ipad|ipod|android/.test(combined)) return null;
  if (/mac/.test(combined)) return "macOS";
  if (/win/.test(combined)) return "Windows";
  if (/linux|x11/.test(combined)) return "Linux";
  return null;
}

export function DownloadButton() {
  const [os, setOs] = useState<"macOS" | "Windows" | "Linux" | null>(null);

  useEffect(() => {
    setOs(detectDesktopOS());
  }, []);

  return (
    <Link href="/download" className="btn-primary">
      {os ? `Download for ${os}` : "Download Macros"}
    </Link>
  );
}
