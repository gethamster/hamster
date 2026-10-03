export const initialCalculator = () => ({
  display: "0",
  accumulator: null,
  operator: null,
  fresh: true,
});
const operations = {
  "+": (a, b) => a + b,
  "-": (a, b) => a - b,
  "×": (a, b) => a * b,
  "÷": (a, b) => (b === 0 ? NaN : a / b),
};
function result(state) {
  const value = operations[state.operator](
    state.accumulator,
    Number(state.display),
  );
  return Number.isFinite(value)
    ? String(Number(value.toPrecision(12)))
    : "Error";
}
export function calculatorInput(state, key) {
  if (key === "C") return initialCalculator();
  if (/^[0-9.]$/.test(key)) {
    const base = state.fresh || state.display === "Error" ? "0" : state.display;
    if (key === "." && base.includes(".")) return state;
    if (base.replace(/[^0-9]/g, "").length >= 12) return state;
    return {
      ...state,
      display: key === "." ? `${base}.` : base === "0" ? key : base + key,
      fresh: false,
    };
  }
  if (state.display === "Error") return state;
  if (key === "=") {
    if (!state.operator || state.fresh) return state;
    return { ...initialCalculator(), display: result(state) };
  }
  if (Object.hasOwn(operations, key)) {
    const display =
      state.operator && !state.fresh ? result(state) : state.display;
    if (display === "Error") return { ...initialCalculator(), display };
    return {
      display,
      accumulator: Number(display),
      operator: key,
      fresh: true,
    };
  }
  return state;
}
