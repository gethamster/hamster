export function shouldSubmitOnEnter(
  event: {
    key: string;
    defaultPrevented?: boolean;
    shiftKey?: boolean;
    isComposing?: boolean;
    keyCode?: number;
  },
  value: string,
  stopAvailable?: boolean,
): boolean;
