// Scintilla source code edit control
// Code++'s replacement for Editor::TickFor, which build.rs
// splices into a copy of src/Editor.cxx in place of upstream's.
// Copyright 1998-2011 by Neil Hodgson <neilh@scintilla.org>
// The License.txt file describes the conditions under which this software may be distributed.

/* ==========================================================================
 * MODIFIED FUNCTION — Code++ carries this in place of the vendored one.
 * ==========================================================================
 *
 * Provenance
 * ----------
 * Upstream's function from `src/Editor.cxx` at the pinned submodule
 * (rel-5-7-0), with the change below. Scintilla is under the HPND
 * licence, which permits modification provided the notice is retained;
 * the notice above is upstream's. It is staged by `build.rs`
 * (`stage_patched_editor`), never applied to the submodule, and
 * fingerprinted there, so a Scintilla bump that changes the function
 * fails the build rather than silently dropping the change.
 *
 * What changed, and why
 * ---------------------
 * Only the caret's blink. Upstream's `InvalidateCaret` invalidates the
 * whole document line the caret is in. With word wrap on, a line wrapped
 * to more rows than the window has is the whole window, so every blink
 * repainted all of it: a flicker twice a second, and a full repaint's
 * CPU, for a caret one row high. A blink now invalidates the caret's row
 * and one row either side of it, which covers a caret drawn at the end
 * of the row before (`DrawCaretInsideSelection`).
 *
 * Everything else keeps upstream's whole line: a drag's caret, several
 * selections (finding each row can cost a layout of its line), a line of
 * no more than three rows, and lines still waiting to be wrapped, whose
 * rows are about to move.
 * ========================================================================== */

void Editor::TickFor(TickReason reason) {
	switch (reason) {
		case TickReason::caret:
			caret.on = !caret.on;
			if (caret.active) {
				const Sci::Position posCaret = sel.MainCaret();
				if (Wrapping() && !wrapPending.NeedsWrap() && !posDrag.IsValid() && (sel.Count() == 1) &&
					(pcs->GetHeight(pdoc->SciLineFromPosition(posCaret)) > 3)) {
					// The location is relative to topLine, the range's rectangle to TopLineOfMain()
					// and is found first, since finding it can refresh the line height
					const Point ptCaret = LocationFromPosition(sel.RangeMain().caret);
					const XYPOSITION yCaret = ptCaret.y +
						static_cast<XYPOSITION>((topLine - TopLineOfMain()) * vs.lineHeight);
					PRectangle rcCaret = RectangleFromRange(Range(posCaret), view.LinesOverlap() ? vs.lineOverlap : 0);
					rcCaret.top = std::max(rcCaret.top, yCaret - vs.lineHeight);
					rcCaret.bottom = std::min(rcCaret.bottom, yCaret + 2 * vs.lineHeight);
					RedrawRect(rcCaret);
					UpdateSystemCaret();
				} else {
					InvalidateCaret();
				}
			}
			break;
		case TickReason::scroll:
			// Auto scroll
			if (HaveMouseCapture()) {
				ButtonMoveWithModifiers(ptMouseLast, 0, KeyMod::Norm);
			} else {
				// Capture cancelled so cancel timer
				FineTickerCancel(TickReason::scroll);
			}
			break;
		case TickReason::widen:
			SetScrollBars();
			FineTickerCancel(TickReason::widen);
			break;
		case TickReason::dwell:
			if ((!HaveMouseCapture()) &&
				(ptMouseLast.y >= 0)) {
				dwelling = true;
				NotifyDwelling(ptMouseLast, dwelling);
			}
			FineTickerCancel(TickReason::dwell);
			break;
		default:
			// tickPlatform handled by subclass
			break;
	}
}
