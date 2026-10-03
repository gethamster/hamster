import { useState } from "react";
import { Button } from "@/components/ui/button";
import { calculatorInput, initialCalculator } from "./calculator-state.mjs";
import "./calculator.css";
const keys = [
  "7",
  "8",
  "9",
  "÷",
  "4",
  "5",
  "6",
  "×",
  "1",
  "2",
  "3",
  "-",
  "0",
  ".",
  "=",
  "+",
];
const labels: Record<string, string> = {
  "÷": "Divide",
  "×": "Multiply",
  "-": "Subtract",
  "+": "Add",
  "=": "Equals",
  ".": "Decimal point",
};
export function Calculator() {
  const [state, setState] = useState(initialCalculator);
  const press = (key: string) =>
    setState((previous) => calculatorInput(previous, key));
  return (
    <section
      className="calculator"
      aria-label="Calculator app"
      tabIndex={0}
      onKeyDown={(event) => {
        if (event.metaKey || event.ctrlKey || event.altKey) return;
        if (
          (event.target as HTMLElement).tagName === "BUTTON" &&
          ["Enter", " "].includes(event.key)
        )
          return;
        const key =
          (
            { Enter: "=", Escape: "C", "*": "×", "/": "÷" } as Record<
              string,
              string
            >
          )[event.key] || event.key;
        if (/^[0-9.+\-=]$/.test(key) || ["C", "×", "÷"].includes(key)) {
          event.preventDefault();
          press(key);
        }
      }}
    >
      <div className="calculator-header">
        <h2>Calculator</h2>
        <Button
          variant="ghost"
          onClick={() => press("C")}
          aria-label="Clear calculator"
        >
          Clear
        </Button>
      </div>
      <output
        className="calculator-display"
        aria-label="Calculator result"
        aria-live="polite"
      >
        {state.display}
      </output>
      <div className="calculator-keys">
        {keys.map((key) => (
          <Button
            key={key}
            variant={key === "=" ? "default" : "outline"}
            className={labels[key] && key !== "." ? "calculator-operator" : ""}
            aria-label={labels[key] || key}
            onClick={() => press(key)}
          >
            {key}
          </Button>
        ))}
      </div>
    </section>
  );
}
