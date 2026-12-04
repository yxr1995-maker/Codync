/** The narrowest the side panel beside a conversation or a canvas goes. */
export const PANEL_MIN = 300
/** What a conversation keeps beside the side panel. */
export const CONVERSATION_MIN = 340

/** Whether the panel fits beside a view `room` wide that keeps `keep`, with room left to drag it; if not, it covers the view. */
export const fitsBeside = (room: number, keep: number, minWidth = PANEL_MIN) => room - keep > minWidth

/** `width` as the panel's width beside a view `room` wide that keeps `keep`: clamped between `minWidth` and `maxWidth`. */
export const fitPanel = (width: number, room: number, keep: number, minWidth = PANEL_MIN, maxWidth = Infinity) =>
  Math.max(minWidth, Math.min(width, maxWidth, room - keep))
