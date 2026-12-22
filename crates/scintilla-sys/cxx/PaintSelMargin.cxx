// Scintilla source code edit control
// Code++'s replacement for Editor::PaintSelMargin, which build.rs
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
 * Only the last step, copying the finished margin to the window when
 * drawing is buffered (Windows' GDI surface). The first glyph of a row
 * may reach one pixel left of the text, into the margin's last column,
 * and `EditView::PaintText` clears and draws that column with each row
 * it paints. Upstream copies the margin over it first, so in every
 * repaint the overhanging pixels of all rows went blank and came back
 * row by row: a shimmer along the text's left edge. Where text will be
 * painted, the margin is now copied without that column. Below the last
 * line, where no text is painted, the margin still fills it.
 * ========================================================================== */

void Editor::PaintSelMargin(Surface *surfaceWindow, const PRectangle &rc) {
	if (vs.fixedColumnWidth == 0)
		return;

	RefreshStyleData();
	RefreshPixMaps(surfaceWindow);

	// On GTK+ with Ubuntu overlay scroll bars, the surface may have been finished
	// at this point. The Initialised call checks for this case and sets the status
	// to be bad which avoids crashes in following calls.
	if (!surfaceWindow->Initialised()) {
		return;
	}

	PRectangle rcMargin = GetClientRectangle();
	const Point ptOrigin = GetVisibleOriginInMain();
	rcMargin.Move(0, -ptOrigin.y);
	rcMargin.left = 0;
	rcMargin.right = static_cast<XYPOSITION>(vs.fixedColumnWidth);

	if (!rc.Intersects(rcMargin))
		return;

	Surface *surface;
	if (view.bufferedDraw) {
		surface = marginView.pixmapSelMargin.get();
	} else {
		surface = surfaceWindow;
	}
	surface->SetMode(CurrentSurfaceMode());

	// Clip vertically to paint area to avoid drawing line numbers
	if (rcMargin.bottom > rc.bottom)
		rcMargin.bottom = rc.bottom;
	if (rcMargin.top < rc.top)
		rcMargin.top = rc.top;

	marginView.PaintMargin(surface, topLine, rc, rcMargin, *this, vs);

	if (view.bufferedDraw) {
		marginView.pixmapSelMargin->FlushDrawing();
		PRectangle rcBelowText = rcMargin;
		// The same test PaintText makes for drawing into this column, where the
		// margin shares the text's window
		if (vs.marginInside && (xOffset == 0) && (vs.leftMarginWidth > 0) && (rc.right > vs.textStart - 1)) {
			const XYPOSITION textBottom = static_cast<XYPOSITION>(
				(pcs->LinesDisplayed() - TopLineOfMain()) * vs.lineHeight);
			PRectangle rcBesideText = rcMargin;
			rcBesideText.right -= 1;
			rcBesideText.bottom = std::clamp(textBottom, rcMargin.top, rcMargin.bottom);
			rcBelowText.top = rcBesideText.bottom;
			if (!rcBesideText.Empty()) {
				surfaceWindow->Copy(rcBesideText, Point(rcBesideText.left, rcBesideText.top), *marginView.pixmapSelMargin);
			}
		}
		if (!rcBelowText.Empty()) {
			surfaceWindow->Copy(rcBelowText, Point(rcBelowText.left, rcBelowText.top), *marginView.pixmapSelMargin);
		}
	}
}
