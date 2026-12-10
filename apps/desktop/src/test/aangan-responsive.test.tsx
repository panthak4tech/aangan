import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { MemoryBreakdownBar } from "@/components/aangan/MemoryBreakdownBar";

describe("MemoryBreakdownBar responsive caption", () => {
  it.each([
    { availableBytes: 20, expectedClass: "left-0" },
    { availableBytes: 50, expectedClass: "-translate-x-1/2" },
    { availableBytes: 90, expectedClass: "right-0" },
  ])("keeps the available-memory label aligned and wrappable at $availableBytes%", ({
    availableBytes,
    expectedClass,
  }) => {
    render(
      <MemoryBreakdownBar
        segments={[{ key: "weights", label: "Weights", bytes: 100, tone: "primary" }]}
        availableBytes={availableBytes}
        availableLabel="Usable budget · Graphics memory"
        format={(bytes) => `${bytes} B`}
      />,
    );

    expect(screen.getByText("Usable budget · Graphics memory")).toHaveClass(
      expectedClass,
      "max-w-[70%]",
      "whitespace-normal",
    );
  });
});
