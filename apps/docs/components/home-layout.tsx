"use client";

import { HomeLayout as FumadocsHomeLayout } from "fumadocs-ui/layouts/home";
import type { ComponentProps, ReactNode } from "react";
import { baseOptions } from "@/lib/layout.shared";

function DivContainer({ className, ref: _ref, ...props }: ComponentProps<"main">) {
  return (
    <div
      id="nd-home-layout"
      {...props}
      className={["flex flex-1 flex-col min-h-dvh [--fd-layout-width:1400px]", className].filter(Boolean).join(" ")}
    />
  );
}

const slots = { container: DivContainer } as const;

export function HomeLayout({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <FumadocsHomeLayout {...baseOptions()} className={className} slots={slots}>
      {children}
    </FumadocsHomeLayout>
  );
}
