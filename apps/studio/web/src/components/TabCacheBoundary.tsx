import { Component, Fragment, type ReactNode } from "react";
import { clearTabCaches } from "../tab-cache.mjs";

/** Guards a view that may render copies kept by `tab-cache.mjs`. A kept copy can hold a shape
 * this build cannot render (its slot's version was not raised). On the first render error, it
 * drops every kept copy in the tab and mounts the view again, which then reads fresh data. A
 * second error is not a kept copy's: it is thrown on, as without this boundary. */
export class TabCacheBoundary extends Component<{ children: ReactNode }, { error: unknown; attempt: number }> {
  state = { error: null as unknown, attempt: 0 };
  static getDerivedStateFromError(error: unknown) { return { error }; }
  componentDidCatch() {
    if (this.state.attempt > 0) return;
    clearTabCaches();
    this.setState({ error: null, attempt: 1 });
  }
  render() {
    if (this.state.error && this.state.attempt > 0) throw this.state.error;
    if (this.state.error) return null;
    return <Fragment key={this.state.attempt}>{this.props.children}</Fragment>;
  }
}
