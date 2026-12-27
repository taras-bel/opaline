import type { Metadata } from "next";
import "./tokens.css";
import "./globals.css";
import "./view-transitions.css";
import StudioHook from "./studio-client";

export const metadata: Metadata = { title: "{{NAME}}" };

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body>
        <StudioHook systemId="{{SYSTEM_ID}}" />
        {children}
      </body>
    </html>
  );
}
