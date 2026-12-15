// One set of linked views per graph, or per named group of static charts.
// Elements own visibility and remounts. Canvas hosts own their view handles.
export class ViewGroup {
  elements = new Set();
  selections = new Map();
  variables = new Map();
  // Custom renderers supply IDs in the low half of the u32 range.
  nextFocus = 0x80000000;

  constructor(onError) {
    this.onError = onError;
  }

  update(slots, order, restyled, restore) {
    for (const entry of this.elements) {
      const index = entry.output();
      const bytes = slots.has(index) && order > (entry.override ?? -1) && this.session.charts[index];
      if (!entry.view) {
        if (bytes) entry.pendingChart?.(bytes);
        continue;
      }
      try {
        if (bytes) entry.view.setChart(bytes);
        if (bytes || restyled || restore?.has(entry.focusKey)) this.session.applyState(entry.view);
      } catch {
        this.onError(entry);
      }
    }
  }

  change(from, change) {
    if (!change.selections.length && !change.variables.length) return;
    const bytes = change.bytes.slice();
    // Share SQL-written selections only after the worker merges the gesture.
    const local = change.selections.filter(name => !this.session?.writes.has(name));
    for (const name of local) this.selections.set(name, bytes);
    for (const name of change.variables) this.variables.set(name, bytes);
    if (local.length || change.variables.length) {
      for (const other of this.elements) {
        if (other === from || !other.view) continue;
        try {
          other.view.setState(bytes, { selections: local, modes: false, views: false });
        } catch {
          this.onError(other);
        }
      }
    }
    if (this.session) {
      from.focusKey ??= this.nextFocus++;
      this.session.change(bytes, from.focusKey, local.length !== change.selections.length);
    }
  }

  focus(entry, bytes) {
    if (!this.session || (bytes === undefined && !entry.focused)) return;
    entry.focusKey ??= this.nextFocus++;
    entry.focused = bytes !== undefined;
    this.session.focus(entry.focusKey, bytes);
  }

  // A sibling can change before this view finishes acquiring its GPU device.
  // Replay only the last change for each name, then the accepted SQL state.
  apply(view) {
    for (const [name, bytes] of this.selections) {
      view.setState(bytes, { selections: [name], variables: false, modes: false, views: false });
    }
    for (const [name, bytes] of this.variables) {
      view.setState(bytes, { selections: false, variables: [name], modes: false, views: false });
    }
    this.session?.applyState(view);
  }
}
