/*
 * Docking.h — Notepad++-compatible plugin docking-manager ABI
 *
 * Part of Code++ (https://git.fiedler.live/tux/code-plus-plus).
 *
 * This header is an independent reimplementation of the Notepad++ plugin
 * ABI. No source has been copied from Notepad++ or its plugin SDK. The
 * ABI surface defined here — message numbers, struct layouts, function
 * signatures, and behavior contracts — is not protected by copyright;
 * the original header source is, and is therefore not used.
 *
 * Code++ is licensed under the MIT License. See LICENSE at the
 * repository root for the full text.
 *
 * Copyright (c) 2026 Max Fiedler and Code++ contributors.
 */

#ifndef CODEPP_NPPCOMPAT_DOCKING_H
#define CODEPP_NPPCOMPAT_DOCKING_H

#include <windows.h>

#ifdef __cplusplus
extern "C" {
#endif

/* tTbData — payload for NPPM_DMMREGASDCKDLG -------------------------
 *
 * The plugin populates this struct (typically as a static / member)
 * and passes a pointer in lParam. The host reads each field; ownership
 * of every pointer-typed field stays with the plugin. The host reads
 * pszName / pszAddInfo / pszModuleName at every call that depends on
 * the value (e.g. UPDATEDISPINFO re-reads pszName as the name the
 * panel is looked up by) — the plugin must keep the buffer alive for
 * the lifetime of the registration.
 *
 * Layout (x64): 72 bytes.
 *   offset  0  HWND          hClient
 *   offset  8  const TCHAR*  pszName
 *   offset 16  int           dlgID
 *   offset 20  UINT          uMask
 *   offset 24  HICON         hIconTab
 *   offset 32  const TCHAR*  pszAddInfo
 *   offset 40  RECT          rcFloat
 *   offset 56  int           iPrevCont
 *   offset 60  (4 bytes padding to 8-align pszModuleName)
 *   offset 64  const TCHAR*  pszModuleName
 *
 * Layout (x86): 48 bytes — pointers are 4-byte-aligned so no padding
 * is needed.
 *
 * Lifetime: the host retains the tTbData POINTER for as long as the
 * registration lives, because NPPM_DMMUPDATEDISPINFO re-reads it.
 * The struct and every buffer its pszName / pszAddInfo /
 * pszModuleName point at must therefore outlive the registration —
 * a stack temporary is a dangling pointer the moment
 * NPPM_DMMREGASDCKDLG returns. Notepad++ imposes the same contract;
 * a plugin that keeps its tTbData as a member of its dialog object
 * (the usual shape) already satisfies it.
 *
 * pszModuleName must be the plugin's own DLL file name INCLUDING the
 * ".dll" extension — what Notepad++'s own header requires, because it
 * persists that string and uses it to find the plugin again on the
 * next start. pszModuleName is also the name
 * NPPM_DMMGETPLUGINHWNDBYNAME finds the plugin's panels by. dlgID is
 * the index of the plugin's FuncItem that opens this panel, for the
 * same reason: a panel that was open when the host last quit is
 * brought back by the host RUNNING FuncItem[dlgID] at the next start
 * — after NPPN_TBMODIFICATION, before NPPN_READY, and even if the
 * plugin registered the panel itself in between. Both Code++
 * and Notepad++ do this. So dlgID must name a command that shows this
 * panel, and never an unrelated one, which would run on every start.
 * A toggle works when it goes by the plugin's own record of whether
 * the panel is open, starting closed — and when the plugin leaves
 * showing the panel at startup to that run: register it from
 * NPPN_TBMODIFICATION if you like, but a plugin that also shows it
 * there has its toggle close it again a moment later. A plugin that
 * sets either field differently still works, but its panel is not
 * restored. A panel whose plugin is missing at a start — uninstalled,
 * disabled, or failing to load — is not shown and not forgotten: it
 * stays open in the saved layout and comes back, by that same run,
 * the next time the plugin loads. Notepad++ keeps it the same way.
 *
 * Code++ also checks who registered a panel before restoring it that
 * way (Preferences > Security, on by default): it runs the saved
 * command only if the registration came from the plugin pszModuleName
 * names. On Linux and macOS the host knows which plugin sent any
 * message, because each plugin's messages reach it by a route of its
 * own, so a registration from any of the plugin's own code on the main
 * thread counts — past the first 128 plugins the host finds, only as
 * on Windows. On Windows SendMessage does not say who sent it, and a
 * registration counts only while Code++ was calling that plugin — its
 * setInfo, a notification, one of its own menu commands, or an
 * NPPM_MSGTOPLUGIN delivered to it. Register your panel from one of
 * those, as nearly every plugin does, and it counts everywhere. A
 * registration that does not count — on Windows one sent from a window
 * procedure, a timer or another thread; on Linux and macOS one from a
 * plugin past the first 128 found, sent outside a call Code++ made into
 * it; anywhere one naming another plugin's module — still gets its
 * panel; but at the next start that panel waits, where it was, until
 * the user opens it again. (On Linux and macOS an NPPM_* sent from any
 * thread but the main thread is declined outright.)
 *
 * Code++ field support: hClient, pszName, dlgID, uMask,
 * pszModuleName are honoured. A registered panel is an ordinary
 * dock panel — it docks to any side, floats, shares a container
 * with other panels as tabs (the host's own Folder as Workspace
 * and Document Map included), reorders by drag, and is persisted
 * in the host's session file by module and name.
 *
 * Registering a panel shows it and gives it the focus, as in
 * Notepad++, so a plugin that registers when its command is first run
 * need not send NPPM_DMMSHOW. One registered while the plugin is
 * loading, from setInfo up to and including NPPN_READY, stays as the
 * saved layout has it, hidden if it has none: nobody asked for it yet.
 * (Notepad++ shows one it has no saved state for then too.)
 *
 * uMask's DWS_DF_CONT_* nibble names the container the panel first
 * opens in, which is what upstream means by it: two panels asking
 * for the same one become two tabs of one group rather than two
 * bands. It applies only until the user moves the panel; from then
 * on the remembered position wins.
 *
 * On Windows hClient is the panel only while it is a direct child of
 * the host's own windows, where NPPM_DMMREGASDCKDLG puts it: a dock
 * container, or the main window while the panel is not on screen. A
 * plugin that destroys hClient, or re-parents it anywhere else
 * (SetParent into a window of its own, or to the desktop), ends the
 * registration. From then on the NPPM_DMM* messages do for that
 * window what they do for one never registered (nothing, though
 * NPPM_DMMSHOW, NPPM_DMMHIDE and NPPM_DMMUPDATEDISPINFO still answer 1,
 * as they do for any handle), the host sends it no DMN_*, and
 * the host does not move, size, show, hide or re-parent it again: it
 * is the plugin's window. The host leaves it styled as it was when
 * docked (WS_CHILD, no caption or frame), so restyle it yourself if
 * you want a top-level window. The panel closes, with no DMN_CLOSE,
 * when the host next lays its panels out. For a panel that was on
 * screen, or a window destroyed inside a container, that is as soon
 * as control is back in the message loop; for one that was hidden
 * nothing shows meanwhile.
 *
 * To dock again, register again and show the panel with NPPM_DMMSHOW:
 * the same window, or a new one under the same pszName. It comes back
 * on the side it was on. A replacement registered before the host has
 * looked takes the panel over in place and keeps it open, so a plugin
 * can destroy its window and register a new one in one go. Do not
 * count on undoing a move by putting the window back yourself: that
 * works only until the host next looks. A window re-parented to the
 * host's MAIN window has not left: it sits where you put it, over the
 * main window, until the next layout pass puts it back in its
 * container. Because a window put back in time is still registered,
 * keep its tTbData alive for as long as the window exists, not only
 * until you move it. And once the host has begun to quit,
 * NPPM_DMMREGASDCKDLG is refused.
 *
 * Registering hClient again while it is still docked is allowed on
 * Windows, and refreshes the registration: the host takes the tTbData
 * given now (which it retains in place of the first, so the first may
 * be let go of), with its pszName, pszModuleName, dlgID, uMask and
 * hIconTab, and answers 1. The panel is shown, as after a first
 * registration, where it was, under the caption and the saved position
 * it was first registered with. The plugin is
 * told the panel's container again, with DMN_DOCK or DMN_FLOAT, as
 * after a first registration and as Notepad++ tells it; only a
 * registration sent from inside the handler of one of those two is not
 * answered with another. So a plugin may register its panel every time
 * it is asked to show it. pszModuleName must be the module the window
 * is registered under, compared regardless of ASCII case; another
 * module's is refused, and so is a registration the host can tell
 * comes from another plugin than the first, since either is a plugin
 * registering a window that is not its own. A second window under the
 * pszName and pszModuleName of a window that is still registered is
 * refused too: destroy the first, or take it out, before registering
 * its replacement, or give the second a name of its own.
 *
 * Notepad++ differs in what it keeps (measured in 8.9.8.1). It never
 * takes a moved window back either, and it accepts the same second
 * registration, of a window that left and of one still docked. But it
 * keeps the first registration for good: the panel stays open with
 * nothing in it, NPPM_DMMSHOW and NPPM_DMMHIDE go on showing and
 * hiding the window wherever it now is, DMN_* still arrive, and
 * NPPM_DMMGETPLUGINHWNDBYNAME still answers the old handle, a
 * destroyed one included. And it takes a second window under a name
 * and dlgID a docked one has, showing it where the first was and
 * hiding the first; Code++ knows a panel by its module and name, and
 * has room for one. A docked window registered again under a new
 * pszName is found there by the old name and by the new, and here by
 * the new one only. Notepad++ also takes such a registration under
 * another pszModuleName.
 *
 * hIconTab is drawn on the panel's tab when uMask carries
 * DWS_ICONTAB; without it the tab carries a generic plugin glyph.
 * rcFloat, iPrevCont and pszAddInfo are stored but not yet acted
 * on: the host decides the floating rectangle itself, and a
 * torn-off panel opens at a third of the main window.
 *
 * On Linux (the GTK backend) the struct is read the same way, but
 * its two handle-typed fields carry toolkit objects:
 *
 *   hClient   a GtkWidget* the plugin created and has not added to a
 *             container or made a window of. The host takes its own
 *             reference, sinking a floating one as a container's add
 *             does — a floating widget's only reference becomes the
 *             host's, so g_object_ref_sink it before registering if you
 *             want to keep one of your own — and puts the widget in a
 *             scrolled container of its own, which is what moves as the
 *             panel docks, floats and tabs. A panel smaller than the
 *             widget's minimum size scrolls rather than painting over
 *             its neighbour. The host shows the widget itself once, as
 *             Notepad++ shows hClient; showing and hiding the panel
 *             after that shows and hides the container, so ask
 *             gtk_widget_is_visible or gtk_widget_get_mapped, not
 *             gtk_widget_get_visible, whether the panel is on screen.
 *             The host never destroys the widget.
 *
 *             The widget is the panel only while it is inside the
 *             host's container. Once you destroy it, or take it out
 *             of that container (to put it in a window of your own,
 *             say), NPPM_DMMSHOW, NPPM_DMMHIDE and the other
 *             NPPM_DMM* messages no longer find it. If it is still
 *             out when control is back in the main loop, the
 *             registration ends: the panel closes, with no
 *             DMN_CLOSE, and the host releases its reference.
 *             Putting the widget back before then leaves the
 *             registration as it was, and so does wrapping it in a
 *             container of your own inside the host's. Hold a
 *             reference of your own before you take the widget out,
 *             as GTK requires of any widget removed from a
 *             container. Never keep the host's container: use it
 *             only before control returns to the main loop, to put
 *             the widget or a wrapper back, since the host releases
 *             it when the registration ends. To dock the widget
 *             again, register it again and show it with
 *             NPPM_DMMSHOW: the panel comes back where it was.
 *   hIconTab  a GdkPixbuf*, drawn on the panel's tab under the same
 *             DWS_ICONTAB rule; the host takes its own reference.
 *             Anything that is not a pixbuf gets the generic glyph.
 *
 * NPPM_DMMREGASDCKDLG refuses there a widget that is already in a
 * container (every widget of the host's own is), a toplevel, and
 * anything that is not a widget. Those checks catch mistakes, not
 * malice: a pointer cannot be tested for being a live object
 * without reading it, so pass only a widget you made. Send the host
 * messages from the main thread only, and not from the widget's own
 * signal handlers that run while the host adopts, moves or lays it
 * out (parent-set, hierarchy-changed, show, size-allocate): those
 * run inside the host's registration or layout pass, where an
 * NPPM_* message may be declined — answered 0. Send it later
 * instead, from an idle. The DMN_* notifications cannot be sent to a
 * widget, which has no window procedure; see "Off Windows" under
 * DMN_* below.
 *
 * On macOS (the Cocoa backend) the same two fields carry AppKit
 * objects:
 *
 *   hClient   an NSView* the plugin created and has not added to a
 *             view, nor made a window's content. The host retains
 *             it for as long as the registration stands and puts it
 *             in a container of its own, which is what moves as the
 *             panel docks, floats and tabs. From then on the host
 *             owns the view's frame, as a Windows host owns a docked
 *             dialog's: it sizes the view to fill the panel through
 *             its autoresizing mask (width and height sizable, with
 *             translatesAutoresizingMaskIntoConstraints on), so lay
 *             the view's own subviews out to follow its size — Auto
 *             Layout inside the view keeps working. Content that does
 *             not fit is clipped at the panel's edge, not scrolled.
 *             The host unhides the view once, as Notepad++ shows
 *             hClient; showing and hiding the panel after that shows
 *             and hides the container, so ask
 *             isHiddenOrHasHiddenAncestor, not isHidden, whether the
 *             panel is on screen. The host never releases the plugin's
 *             own reference. A plugin that takes the view out of the
 *             host's container — removeFromSuperview, or adding it to
 *             another view — ends the registration, and the panel
 *             closes, with no DMN_CLOSE. Unlike on Linux, that goes
 *             for a view of your own inside the host's container too:
 *             the view must stay the container's direct subview. To
 *             dock a view again, register it again and show it with
 *             NPPM_DMMSHOW: the panel comes back where it was.
 *   hIconTab  an NSImage*, drawn on the panel's tab under the same
 *             DWS_ICONTAB rule; the host retains it. Anything that is
 *             not an image gets the generic glyph.
 *
 * NPPM_DMMREGASDCKDLG refuses there a view that is already in a view
 * (every view of the host's own is), one that belongs to a window,
 * and anything that is not a view — mistakes, not malice, as on
 * Linux, so pass only a view you made. The DMN_* notifications go to
 * messageProc, as on Linux. Send the host messages from the main
 * thread only, and not from the view's own layout overrides
 * (setFrameSize:, resizeSubviewsWithOldSize:, layout) or from its
 * superview and window callbacks (viewWillMoveToSuperview: and the
 * like): the host resizes and moves the view from inside its own
 * layout pass, where an NPPM_* message is declined — answered 0.
 * Send it later instead, from a dispatch_async to the main queue.
 */
typedef struct tTbData_ {
    HWND        hClient;        /* plugin's docking-dialog HWND */
    const TCHAR *pszName;       /* display title (also the lookup name) */
    int         dlgID;          /* index of the FuncItem that opens this panel */
    UINT        uMask;          /* DWS_* flags (see below) */
    HICON       hIconTab;       /* optional title-bar icon (NULL if none) */
    const TCHAR *pszAddInfo;    /* extra info shown in the title bar */
    RECT        rcFloat;        /* preferred floating position */
    int         iPrevCont;      /* previous container id (CONT_*) */
    const TCHAR *pszModuleName; /* the plugin's DLL file name, e.g. L"MyPlugin.dll" */
} tTbData;

/* Container ids, used in iPrevCont and packed into DWS_DF_CONT_* */
#define CONT_LEFT   0
#define CONT_RIGHT  1
#define CONT_TOP    2
#define CONT_BOTTOM 3
#define DOCKCONT_MAX 4  /* first number a floating container can have */

/* DWS_* — Docking Window Style flags packed into tTbData.uMask.
 *
 * Two disjoint bit ranges:
 *   bits  0..7  — content flags (which extra UI elements the host
 *                 should render). Floating-only mode honours
 *                 DWS_ICONTAB; the rest are stored for future use.
 *   bits 28..31 — default-container nibble. Combined with
 *                 DWS_DF_FLOATING in bit 31; the four-valued
 *                 (CONT_LEFT/RIGHT/TOP/BOTTOM) container id sits in
 *                 bits 28..30.
 */
#define DWS_ICONTAB         0x00000001  /* hIconTab visible on the tab strip */
#define DWS_ICONBAR         0x00000002  /* hIconTab visible in the title bar */
#define DWS_ADDINFO         0x00000004  /* pszAddInfo visible in title bar */
#define DWS_USEOWNDARKMODE  0x00000008  /* plugin renders its own dark mode */
/* Without DWS_USEOWNDARKMODE, the Windows host subclasses a panel's
 * window and its controls when the panel is registered, and styles them
 * for the dark scheme while it is on, at registration and at each scheme
 * change; Notepad++ themes the panel at registration (measured). The
 * panel's title bar is the host's own. On Linux and macOS the toolkit
 * draws a panel in the scheme already. */

#define DWS_DF_CONT_LEFT    (CONT_LEFT   << 28)  /* 0x00000000 */
#define DWS_DF_CONT_RIGHT   (CONT_RIGHT  << 28)  /* 0x10000000 */
#define DWS_DF_CONT_TOP     (CONT_TOP    << 28)  /* 0x20000000 */
#define DWS_DF_CONT_BOTTOM  (CONT_BOTTOM << 28)  /* 0x30000000 */
#define DWS_DF_FLOATING     0x80000000           /* open floating */

/* DMN_* — notifications about a docked dialog.
 *
 * These do NOT go through beNotified. Each is an ordinary WM_NOTIFY
 * sent to the plugin's own hClient window procedure:
 *
 *   wParam          0
 *   lParam          NMHDR*
 *   nmhdr.code      MAKELONG(DMN_xxx, container)
 *   nmhdr.hwndFrom  DMN_CLOSE, DMN_DOCK, DMN_FLOAT: the host's MAIN
 *                   window (the one in NppData). DMN_SWITCHIN,
 *                   DMN_SWITCHOFF, DMN_FLOATDROPPED: the panel's
 *                   container, a window of the host's that hClient
 *                   is inside.
 *   nmhdr.idFrom    0
 *
 * That is Notepad++'s shape, field for field, measured against
 * Notepad++ 8.9.6 with a probe plugin loaded into both hosts — so a
 * plugin written against the upstream headers needs no change. Two
 * details a plugin relies on without noticing:
 *
 *   - Switch on LOWORD(nmhdr.code). The high word carries the
 *     container number for DMN_DOCK and DMN_FLOAT, so comparing the
 *     whole code fails for every panel docked anywhere but the left.
 *   - hwndFrom is the main window for DMN_CLOSE, DMN_DOCK and
 *     DMN_FLOAT. Notepad++'s docking-dialog template ignores a
 *     WM_NOTIFY whose hwndFrom is not the main window it was
 *     initialised with — which is also why it never sees the other
 *     three, below.
 *
 * DMN_CLOSE fires when the user closes the panel from the X on its
 * group's caption; the high word is 0. The panel is hidden, never
 * destroyed: hClient stays alive, its position is remembered, and a
 * later NPPM_DMMSHOW reopens it there — so a plugin should treat
 * DMN_CLOSE as "the user hid me" and update its own menu state, not
 * as a teardown signal. Sent before the panel hides, as upstream does.
 *
 * DMN_DOCK / DMN_FLOAT tell the plugin which container its panel is
 * in. For DMN_DOCK the high word is the CONT_* value of the side the
 * panel is docked to — the same numbering DWS_DF_CONT_* uses on the
 * way in. For DMN_FLOAT it is a number >= DOCKCONT_MAX identifying
 * the floating window, which carries no meaning a plugin can act on.
 * Sent once when the panel is registered, naming the container it
 * will open in, and again whenever it moves to a different container:
 * docked to floating, floating to docked, one side to another, or one
 * floating window to another. Moving between two panels on the same
 * side is not a container change (a side is one container), and
 * neither is hiding and re-showing a panel — so neither sends
 * anything. On Windows, registering a panel that is already
 * registered sends it again, and only it, as Notepad++ sends it on
 * every registration.
 *
 * One deliberate difference from Notepad++: docking a floating panel
 * back by double-clicking its caption, Notepad++ sends DMN_FLOAT
 * (with the docked side's number) rather than DMN_DOCK. Code++ sends
 * DMN_DOCK whenever the panel ends up docked. And one timing
 * difference, in one case only: a panel registered from INSIDE a
 * DMN_DOCK / DMN_FLOAT handler is told its container after that
 * handler returns, not before its own NPPM_DMMREGASDCKDLG returns.
 * The host queues notices raised during a delivery rather than
 * nesting them, so a plugin cannot drive the host's stack arbitrarily
 * deep; every notice is still delivered, in order.
 *
 * DMN_SWITCHIN, DMN_SWITCHOFF and DMN_FLOATDROPPED tell a panel how it
 * is being shown. Their code is the bare number, with nothing in the
 * high word — Notepad++'s own panels compare the whole code for these.
 *
 *   - DMN_SWITCHIN: the panel came on screen. Its tab is now the one
 *     its group shows, and it had been hidden or behind another tab.
 *   - DMN_SWITCHOFF: another tab of the panel's group was brought in
 *     front of it; the panel is still open, behind it. A panel that is
 *     closed gets no DMN_SWITCHOFF: DMN_CLOSE, or the plugin's own
 *     NPPM_DMMHIDE, already says so.
 *   - DMN_FLOATDROPPED: the panel has been laid out somewhere new —
 *     shown, or its group moved, resized, floated or docked, or its tab
 *     bar came or went. Docked panels get it too, despite the name, as
 *     they do in Notepad++. A plugin that keeps a window of its own
 *     positioned over its panel moves it here.
 *
 * Each is sent once, on the change. Notepad++ also repeats
 * DMN_SWITCHIN when a panel already in front is shown or its tab
 * clicked again, or moves to another container while in front, and
 * sends DMN_FLOATDROPPED to every panel of a container whenever it
 * lays the container out, a plain tab switch included; Code++ sends
 * none of those repeats. A resize — of the window, a band, a floating
 * panel — is reported on Windows and macOS when it ends, not at every
 * step of the drag; on Windows minimizing the window reports nothing,
 * and restoring it reports only what changed meanwhile. On Linux a
 * resize is reported as it goes, at most once a pass of the main
 * loop, since there is no telling when a resize the window manager
 * drives has ended: nearer Notepad++, which reports every step, than
 * the other two are. On Windows and macOS a panel's window or view has
 * its new place and size by the time its plugin is told, a panel
 * behind its group's front tab included. On Linux what a change to
 * the arrangement owes — a show, a close, a tab switch, a float, a
 * dock — is sent before GTK has laid that change out, so in the
 * handler the panel's widget may still have its old size; a plugin
 * that needs the new geometry follows the widget's size-allocate
 * signal. A resize is reported once GTK has laid it out. No DMN_* is
 * sent from the moment the host begins to quit, which comes before it
 * sends NPPN_BEFORESHUTDOWN — not even DMN_CLOSE for a panel closed
 * meanwhile.
 * When one change owes several notifications they go out in this
 * order: DMN_DOCK / DMN_FLOAT, then every DMN_SWITCHIN, then every
 * DMN_SWITCHOFF, then every DMN_FLOATDROPPED — so a tab switch tells
 * the panel coming in before the one it replaced, as Notepad++ does.
 * One queued behind a handler (see above) that is no longer true when
 * its turn comes — a DMN_SWITCHIN for a panel closed meanwhile — is
 * dropped rather than sent. And handlers that keep changing the layout
 * in answer to these — two panels each bringing itself back to the
 * front whenever told it went behind — are cut off: past 768
 * notifications worked through in one delivery, sent or dropped as no
 * longer true, Code++ drops the rest and logs a warning.
 *
 * On Windows these three come from the panel's container window, as
 * they do in Notepad++, and not from the main window: in Code++ the
 * group window hClient is a child of. So a handler behind the
 * docking-dialog template's hwndFrom check never sees them, in either
 * host: handle them without it. Do not keep the container's handle —
 * the host makes a new window for a group that floats or docks — and
 * do not take it for hClient's parent: in Notepad++ hClient's parent
 * is a child of the container. IsChild(nmhdr.hwndFrom, hClient) holds
 * in both. Of what is said here about Notepad++'s own behaviour, only
 * that the container sends them as tabs switch was measured, with a
 * probe plugin; the rest (when it repeats them, that docked panels get
 * DMN_FLOATDROPPED, that a closed panel gets no DMN_SWITCHOFF, that a
 * resize is reported at every step, the order, the windows' parents)
 * was read from its source.
 *
 * Off Windows — on Linux and macOS, where hClient is a widget or a
 * view — the same notifications go to the plugin's messageProc
 * export instead: message WM_NOTIFY (0x004E), lParam the same NMHDR,
 * and wParam the panel's hClient, the only way left to say which of
 * the plugin's panels the notification is about. hwndFrom is the npp
 * handle for every DMN_*, these three included: the host's containers
 * are its own, and no handle to one would be of use to a plugin — its
 * own view says where the panel is. The return value is ignored.
 * Everything else above holds as written, the ordering and the
 * queueing included.
 */
#define DMN_FIRST        1050
#define DMN_CLOSE        (DMN_FIRST + 1)  /* user closed the panel (panel hidden) */
#define DMN_DOCK         (DMN_FIRST + 2)  /* panel is docked; HIWORD(code) = CONT_* */
#define DMN_FLOAT        (DMN_FIRST + 3)  /* panel is floating; HIWORD(code) >= 4 */
#define DMN_SWITCHIN     (DMN_FIRST + 4)  /* panel came on screen */
#define DMN_SWITCHOFF    (DMN_FIRST + 5)  /* panel went behind another tab */
#define DMN_FLOATDROPPED (DMN_FIRST + 6)  /* panel laid out anew */

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* CODEPP_NPPCOMPAT_DOCKING_H */
