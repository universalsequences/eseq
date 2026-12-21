# Piano roll

The **piano roll** is a pitch-and-time editor for the notes a pattern or take holds. It shows one track's pattern, or one take, with pitch running up a keyboard and time running left to right, and an **automation lane** underneath for per-step values. Nothing in it is a separate kind of data: a note drawn here is a step in the pattern, and a step entered in the grid appears here as a note.

Use it for what the grid is poor at: chords, melodic lines across a wide range, notes longer or shorter than a step, notes placed slightly off the grid, and velocity or lock curves you want to see as a shape. For entering rhythms, the [step sequencer](sequencer-tour) is usually quicker.

## How notes map onto steps

The piano roll's time axis is the pattern's steps. Every note belongs to the step it starts in, and it carries three things:

- a **pitch**, as a transpose in semitones. C4 is a transpose of 0, the same as an unchanged step; the keyboard spans C0 to C8 (−48 to +48).
- a **duration** in steps, from 1/32 of a step upward. It can be shorter or longer than one step.
- an **offset** inside the step, from 0 up to one step. This is microtiming kept for each note: a note drawn at step 5 plus a quarter starts a quarter of a step late. Once a step has been edited here, its notes' offsets set its timing: the step's Delay is set to 0 and no longer applies.

A step that holds several notes is a **chord**. Each chord note keeps its own pitch, duration and offset. A step holds up to 12 notes. In the step grid a chord step is still one lit step, and the step's Duration value is that of its longest note.

The other step values (velocity, pan, retrig and the rest) and every parameter lock belong to the step, not to the note. The notes of a chord therefore share one velocity and one set of locks.

Moving a note to another step does not take these values with it. The note plays with the velocity and locks of the step it lands on, and the step it left keeps its own.

A note's label shows its pitch, plus the offset when there is one, for example `E4 +0.25`. Pitch names use sharps: E♭4 is labelled `D#4`.

The ruler counts bars and beats, as in the arrangement: 1, 1.2, 1.3, 1.4, 2 and so on. A pattern plays in its own timebase (the Speed field below), and the ruler follows it: at 1/16 a step is a sixteenth note, so a 16-step pattern is one bar and step 9 is at 1.3; at 1/32 the same 16 steps are half a bar.

Note: the piano roll shows the notes stored in the source. Bar transposes, the scene transpose, process lanes such as xpose and grab, and MIDI effects change notes as they play and are not drawn here; see [Process lanes](process-lanes) and [MIDI effects](midi-effects).

## Open the piano roll

The piano roll opens in the device panel, in place of the track's instrument and effects. It shows the current track, and it follows the track selection.

- Double-click a track's name in the sequencer or in its mixer strip. Double-click again to return the panel to the devices.
- Press Shift-Tab to switch the device panel between the devices and the piano roll.
- Choose View > Piano Roll.
- In the arrangement, double-click a clip's title bar. The piano roll opens on that clip's source; see "Arrangement clips" below.

Double-clicking the name of a track with no instrument opens the instrument picker instead. On opening, the view zooms to fit the notes already in the source.

![The piano roll on a 16-step pattern: the clip column on the left, notes over the keyboard, and the Velocity automation lane below.](images/piano-roll.png)

## The clip column

The column at the left says what is being edited, and holds the clip's settings in folding sections, laid out like the audio clip editor's. Click a section's header to fold or open it.

The top line is the track name. Under it is the **source**:

- **Pattern 1 (scene)** — the pattern the track is playing now, chosen by the scene or by a launched cell.
- **Pattern 3 — 2 clips** — a pattern opened from the arrangement, with the number of clips that use it.
- A take's name — a take opened from the arrangement.

Positions and lengths read bar.beat.sixteenth, like the ruler. Drag any of the three numbers, or click one and type.

**Clip**

- **Start** is where the clip begins in its source. For the pattern playing in the session it is where its loop starts, and moving it moves the loop. For an arrangement clip it is the clip's offset (see below).
- **Duplicate** doubles the playing pattern and repeats its steps into the new half, up to 256 steps. It appears for the pattern playing in the session, and is greyed out while the loop starts after 1.1.1.
- **Loop** is lit for a pattern and dark for a take. It is not a switch yet. It states the difference between the two: a pattern repeats to fill its clip, a take plays once from start to end.
- **Position** is where a pattern's loop starts. Changing it moves the whole loop and keeps its length.
- **Length** is the loop's length. For a take it is the take's length, up to 4,096 steps; lengthening a take adds silence at its end.
- **Pattern Length** is how much the pattern holds, up to 256 steps. It is separate from the loop. Steps past it are hidden; they are kept, and come back when the pattern grows. A loop that reaches past it lengthens the pattern.

A pattern plays only its loop, over and over. Notes outside the loop are kept and stay in the editor, drawn dimmed. They do not play, and they play again once the loop covers them. Use this to pick a loop out of a longer pattern: record or write 4 bars, then set the loop to the one bar you want.

The orange loop bar along the top of the ruler is the same as the audio clip editor's. Drag its ends to resize the loop, or its middle to move it. The time outside the loop is shaded, and the time past the pattern's length is shaded darker. A take plays once from 1.1.1, so only the end of its bar moves.

The loop belongs to the pattern, so every arrangement clip of the pattern plays the same loop, and the loop is saved with the project.

The step sequencer shows the loop too, but only when it is not the whole pattern: the steps outside it are drawn grey, a thin orange line runs under the steps it plays, and the strip under the tracks reads **Loop 5–12** next to **Steps**. The loop is set only here, in the piano roll.

**Notes** works on the selected notes, or on every note when none is selected; the header says which. Each button is one undo step.

- **Transpose**: −12, −1, +1 and +12 semitones.
- **÷2** and **×2** halve or double the notes' timing and lengths, measured from the first note. ×2 refuses when a note would land past the end of the source; lengthen it first.
- **Reverse** plays the notes backwards in time: the last note's end becomes the first note's start.
- **Invert** flips the pitches: the highest note becomes the lowest.
- **Legato** stretches each note to the next note's start, and the last one to the end of the source.
- **Quantize** is the same as the right-click menu's Quantize.

**Groove** shows for the pattern playing in the session. **Speed** is the pattern's timebase, **Swing** its swing amount and **Swing On** the note value that swings. They belong to the pattern, so two scenes can play the same track at different speeds.

Editing a pattern here changes the pattern itself, so every scene and every clip that plays it hears the change. To change one place only, duplicate the pattern first; see [Patterns and scenes](patterns-and-scenes).

## Edit notes

The note area needs keyboard focus for its keys. Click in it first.

With the mouse:

- Double-click empty space to add a note. It starts at the grid line nearest the click. The new note takes the duration of the last note you drew or resized, which starts at one step.
- Click a note to select it. Drag across empty space to select every note the rectangle touches. Click empty space to clear the selection and park the cursor.
- Drag a note to move it in pitch and time. If it is selected, the whole selection moves.
- Drag a note's right edge to change its duration. If it is selected, every selected note changes by the same amount. The left edge does not move; to start a note earlier or later, drag the whole note.

Moving and resizing are snapped, with one exception. While the note or its end edge stays inside the grid cell it started in, it moves freely; for a moved note this sets its offset within the step. Once it leaves that cell it snaps to the grid lines on screen. The grid lines follow the zoom, so zooming in gives a finer grid.

With the keyboard, when notes are selected:

- Left and Right move them one step earlier or later; with Shift, four steps.
- Up and Down move them one semitone; with Shift, four semitones.
- Backspace or Delete removes them.
- Command-C copies them. Command-V pastes the copied notes at the cursor, keeping their spacing and pitches, and selects the pasted notes.
- Escape clears the selection.

Command-A selects every note in the source. Selecting part of a chord and pressing Delete removes only those notes; the rest of the chord stays.

Each edit is one step of undo (Command-Z).

## Move around

- Scroll to move up and down the keyboard; scroll sideways to move along the pattern.
- Scroll over the ruler, or pinch, to zoom in time. The + and − keys also zoom when the note area has focus. The view shows between 4 and 256 steps.
- Scroll over the keyboard to make the note rows taller or shorter.
- Click the ruler to move the cursor. The cursor sets where Command-V pastes.

The playhead runs through the notes while the source is playing.

## A chord and a velocity shape

This example writes one chord and shapes it. Start with an empty 16-step pattern on a synth track, open the piano roll, and click in the note area.

1. Double-click at the start of step 1 on the C4 row. A one-step C4 appears.
2. Double-click at step 1 on the D#4 row (E♭4, three semitones above C4), then on the G4 row. The step now holds a three-note C minor chord. The step grid shows step 1 lit, and nothing else.
3. Drag across empty space around the three notes to select them (or press Command-A), then drag the right edge of one of them to step 9 (ruler mark 1.3). All three now last eight steps, and the chord sustains for half the pattern.
4. Double-click at step 9 (ruler mark 1.3) on the D4 row. Because the last resize left the draw length at eight steps, D4 is eight steps long.
5. In the automation lane, with **Velocity** chosen, drag the point at step 9 down to about 0.5.

The pattern now plays a held C minor chord followed by a softer D4. The three chord notes share step 1's velocity, so the lane has one point for them, not three.

## The automation lane

The automation lane shows one value for each step of the source. Choose the value from the **Lane** menu at its left. The numbers beside it are the value's maximum and minimum, with the value being edited between them.

The menu always lists the step values: Duration, Velocity, Delay, Aux A, Transpose, Pan, Sync, Retrig and Rate. It also lists every instrument, effect, MIDI effect and rack-macro control that already has a parameter lock somewhere in the track's current pattern. Device controls carry a prefix: `inst` for the instrument, `rack` for a rack macro, and the device's name for an audio or MIDI effect, for example `inst Cutoff Hz`.

Note: Delay affects only steps entered in the step grid. On a step written in the piano roll, move the note instead.

To get a control into the menu, lock it on one step first: select the step and turn the control in the device panel, or record a knob movement. [Parameter locks](parameter-locks) describes both.

Each point sits at a note's start. A line from the point spans the note's duration. A device lane also shows locks on steps without a note, as a point with no line.

- Click or drag a point, or anywhere on its line, up or down to set that step's value. A drag stays on the step it started on.
- Double-click a point, or Option-click it, to clear it. A step value returns to its default; a device lock is removed.

For a step value every note has a value, so every point is drawn in the track color. For a device control, colored points are locks. A gray point shows the value the step plays without a lock: the pattern's base value, or an earlier off-step lock that still holds. Dragging a gray point creates a lock on that step.

Note: device-control lanes read and write only the track's current pattern. When the piano roll shows a take, or an arrangement clip whose pattern the track is not playing, a device lane is empty and cannot be edited. Step-value lanes work for every source.

To remove every lock on a control at once, right-click the control in the device panel and choose **Clear p-locks**.

## Arrangement clips

Opened from the arrangement, the piano roll edits the source of the selected clip, which may be a pattern or a take. Clicking a different clip retargets it. With no clip selected, the piano roll shows **No clip selected**. Double-clicking empty space in an arrangement lane creates an empty take clip there and opens the piano roll on it.

For a clip, the Clip section changes:

- **Start** is the point of the source at which the clip begins (its offset). On a pattern clip, an offset in the second half of the pattern is shown before 1.1.1: one sixteenth before the start of a 16-step pattern means the clip starts one step before the pattern's first step, as a pickup.
- **Song Start** and **Song End** are the clip's position in the song. Changing them moves or resizes the clip, as dragging it in the arrangement does.

The ruler marks where the clip begins in the source. When the clip is shorter than one pass of the pattern, the section it plays is highlighted; when it covers several passes, the ruler shows how many. On a pattern clip you can also drag inside the length band to slide the offset.

Start and Song Start/End change where and how much of the source plays. They do not change the notes. Changing notes in a pattern opened from a clip changes every clip that uses that pattern, as the source line's clip count warns.

See [Arrangement](arrangement) for placing and moving clips, and [Recording](recording) for recording takes.
