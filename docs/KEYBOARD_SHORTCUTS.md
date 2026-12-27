# Keyboard shortcuts

Shortcuts work when the editor window has focus. On macOS, `Ctrl` below means `⌘`.

These are the keys Concat ships with. Every one in the tables below except the window's own (see [Fixed keys](#fixed-keys)) can be changed in **Settings > Shortcuts**: click a row, press the new keys, or press `Escape` to cancel. A key another action already has moves to the new one, and the old action is left with no key until its row's Reset gives it back; **Reset all** puts every key back as shipped. The menus and the timeline's tooltips show the keys as they are now bound. The Shortcuts page is a desktop one; phones have no keyboard to bind.

Single-key shortcuts don't fire while typing in a text field.

On the start screen only `Ctrl` + `O`, `Ctrl` + `Q` (Windows/Linux) and `Ctrl` + `W` (macOS) work. `Escape` closes the sheet or dialog on top.

## Playback and navigation

| Shortcut | Action |
| --- | --- |
| `Space` | Play / pause |
| `J` | Shuttle backward: press again to step up through 1x, 2x, 4x, 6x and 8x reverse |
| `K` | Stop shuttling and pause |
| `L` | Shuttle forward: press again to step up through 1x, 2x, 4x, 6x and 8x |
| `Home` / `End` | Go to start / end of timeline |
| `↑` / `↓` | Go to the previous / next cut: the nearest clip start or end on any track |
| `Shift` + `M` | Add a marker at the playhead |
| `Ctrl` + `Shift` + `M` | Delete the nearest marker within half a second of the playhead |
| `Alt` + `↑` / `Alt` + `↓` | Jump to the previous / next marker and pause |
| `←` / `→` | Step one frame back / forward |
| `Shift` + `←` / `→` | Step ten frames back / forward (follows whatever key steps one) |

## Editing

| Shortcut | Action |
| --- | --- |
| `Ctrl` + `B` | Split the selected clips at the playhead (every clip under it when nothing is selected) |
| `B` | Toggle the split (razor) tool |
| `Q` | Delete left: cut the clip from its start up to the playhead |
| `W` | Delete right: cut the clip from the playhead to its end |
| `F` | Freeze frame at the playhead |
| `Delete` / `Backspace` | Delete selection |
| `Shift` + `Delete` / `Backspace` | Ripple delete (close the gap) |
| `Ctrl` + `Z` | Undo |
| `Ctrl` + `Shift` + `Z`, or `Ctrl` + `Y` on Windows/Linux | Redo |
| `Ctrl` + `A` | Select all |
| `Ctrl` + `Alt` + `A` | Select every caption so position, rotation, scale, alignment and style can be changed together |
| `Ctrl` + `F` | Smart search: media names, timeline clips and every caption word in one box |
| `Ctrl` + `C` / `Ctrl` + `V` | Copy / paste |
| `Ctrl` + `X` | Cut the selected clips: copy them and take them off the timeline |
| `Ctrl` + `D` | Duplicate the selected clip |
| `I` | Set the in point at the playhead (or in the source preview while one is open) |
| `O` | Set the out point at the playhead (or in the source preview while one is open) |
| `Alt` + `X` | Clear the in / out points |
| `Alt` + `A` | Select every unlocked clip crossing the in / out range |
| `Alt` + `S` | Swap the two selected clips on one unlocked track |
| `Ctrl` + `Alt` + `Shift` + `S` | Save a local draft snapshot of the project |
| `Ctrl` + `Alt` + `Shift` + `Z` | Restore the newest local draft snapshot |
| `H` | Toggle the pan (hand) tool |
| `A` | Switch back to the select tool |
| `T` | Add a text title at the playhead |
| `N` | Toggle snapping |
| `M` | Mute / unmute the selected clip |
| `S` | Toggle preview axis overlay |
| `Alt` + `R` | Reverse the selected clip |
| `Ctrl` + `R` | Rotate the selected clip |
| `Ctrl` + `Shift` + `R` | Open the Speed panel for the selected clip: preset rates (0.25x to 16x), slider, pitch and speed curve |
| `Alt` + `M` | Mirror the selected clip |
| `Shift` + `F` | Fit the selected clip to frame |
| `Alt` + `Shift` + `F` | Fill the frame with the selected clip |
| `Ctrl` + `Alt` + `E` | Enhance the selected clip |
| `Ctrl` + `Shift` + `S` | Detach audio from the selected clip |
| `Ctrl` + `Alt` + `K` / `Ctrl` + `Alt` + `J` | Keep only / remove the voice of the selected clip |
| `Ctrl` + `G` / `Ctrl` + `Shift` + `G` | Group / ungroup selected clips |
| `Ctrl` + `Alt` + `G` / `Ctrl` + `Alt` + `O` | Make / open a compound clip |
| `Ctrl` + `L` | Lock or unlock the selected track |
| `Ctrl` + `Alt` + `D` | Duck audio under the selected clip |
| `Ctrl` + `Alt` + `R` / `Alt` + `Shift` + `R` | Auto reframe to vertical / square |
| `Ctrl` + `Shift` + `P` | Polish captions |
| `Ctrl` + `Shift` + `C` | Open the captions page |
| `Ctrl` + `Shift` + `A` | Deselect all |
| `Ctrl` + `Shift` + `E` | Save the frame under the playhead |
| `Ctrl` + `Alt` + `M` / `Ctrl` + `Alt` + `L` | Toggle magnetic timeline / linkage |

`Q` and `W` cut the selected clips the playhead is over, as one undo step; with nothing selected they cut the one clip under the playhead, and ask you to select one when there are several. On a magnetic timeline the gap closes up, and after `Q` the playhead lands on the frame it was showing. Both are also in a clip's right-click menu, which is the **More** menu on a phone.

**In / out range and replace media.** Press `I` and `O` to mark an in point and an out point on the timeline; a tinted band and `I` / `O` ruler flags show the range. The strip under the timeline toolbar has buttons for 选集, 删选区, 仅保留选区, 向左全选 and 向右全选. With a magnetic timeline, 删选区 closes the gap; otherwise it leaves one. When you open Export while both marks are set, the export sheet offers **仅导出入出点范围** (on by default) so only that stretch is written. While a source preview is open on the monitor, `I` and `O` mark the source file instead, and the strip at the bottom of the monitor shows the source range and **插入时间线**, which places that stretch at the timeline's playhead; dragging a card of the marked file into the timeline also lands only the marked stretch. Right-click a media clip and choose **替换素材…** to swap its file while keeping its place, length, speed, effects and keyframes; the new file starts from its beginning.

Hold `Alt` and drag a clip's leading or trailing edge on the timeline to change its length and constant speed together: the same source window plays faster or slower to fill the new length (1/16x to 16x, or the clip's shortest allowed length), with a live pace and length readout above the lanes. A trailing-edge drag follows the pointer and ripples what comes after on a magnetic timeline; a leading-edge drag keeps the tail anchored. Clips with a speed curve are not stretched this way; change them in the Speed panel. `Ctrl` + `Shift` + `R` opens that panel, where one click on a preset chip sets a common rate, and the target-duration field takes a length in seconds and solves the rate for it (orange badge on a slowed selected clip, blue on a sped-up one; drag the badge sideways to stretch or squeeze the duration). The same panel carries AI frame interpolation and **Motion blur** with a shutter-angle slider (0-360°), which maps the shutter onto the built-in directional blur for retimed clips.

`J` / `K` / `L` shuttle the timeline like a tape deck: `L` starts forward, repeated presses step 1x → 2x → 4x → 6x → 8x, `J` does the same backward, and `K` (or `Space`) stops. The current pace shows above the monitor.

## Project and app

| Shortcut | Action |
| --- | --- |
| `Ctrl` + `S` | Save project |
| `Ctrl` + `E` | Export |
| `Ctrl` + `I` | Import media |
| `Ctrl` + `,` | Settings |
| `Ctrl` + `=` / `Ctrl` + `+` | Zoom timeline in |
| `Ctrl` + `-` | Zoom timeline out |
| `Shift` + `Z` | Zoom timeline to fit: the whole cut across the lane area (the tray's Fit button) |

## Fixed keys

These belong to the window and can't be rebound; Settings > Shortcuts refuses them.

| Shortcut | Action |
| --- | --- |
| `Ctrl` + `O` | Open project |
| `Ctrl` + `W` | Close project (close window on macOS) |
| `Ctrl` + `Q` | Quit (Windows/Linux) |
| `F10`, `Alt` + `F` / `E` / `V` | Open app menus (Windows/Linux) |
| `Escape` | Close the sheet on top; cancel a rebind in Settings > Shortcuts |
