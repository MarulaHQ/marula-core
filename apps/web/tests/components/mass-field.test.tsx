import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { MassField } from "../../components/stock/mass-field";

describe("MassField", () => {
  it("labels the input with the effective unit and forwards edits", () => {
    const onChange = vi.fn();
    render(
      <MassField
        id="weight"
        label="Per-unit weight"
        unit="kg"
        value="1.5"
        onChange={onChange}
        testId="weight-input"
      />,
    );
    expect(screen.getByLabelText("Per-unit weight (kg)")).toBeInTheDocument();
    const input = screen.getByTestId("weight-input");
    expect(input).toHaveValue("1.5");
    expect(input).toHaveAttribute("inputmode", "decimal");
    fireEvent.change(input, { target: { value: "2.25" } });
    expect(onChange).toHaveBeenCalledWith("2.25");
    fireEvent.change(input, { target: { value: "" } });
    expect(onChange).toHaveBeenLastCalledWith("");
  });
});
