# Glide design

This is how Glide looks, reads and behaves, and why. Follow it for anything a person can see or hear. It’s written for people and coding agents alike, and `npm run check` enforces the parts a test can check.

| File | What it’s for |
| --- | --- |
| [DESIGN.md](DESIGN.md) | The rules, the foundations and the decisions |
| [design/FLOWS.md](design/FLOWS.md) | Every step a person can take, including when things go wrong |
| [design/SCREENS.md](design/SCREENS.md) | A picture of every screen, with its name |
| [design/COMPONENTS.md](design/COMPONENTS.md) | Measurements, states, behavior and accessibility of each part |
| [design/prototype.html](design/prototype.html) | Every screen, working. Open it in a browser |
| [design/tokens.json](design/tokens.json) | Colors, sizes, corners and timing. `npm run design` turns it into [app/tokens.css](app/tokens.css) |

**Where things stand.** Glide runs on Windows. The prototype is the design, and the app follows it. [What’s built](#whats-built) lists the gaps.

## The idea

Glide is for people who don’t want to learn another app. They say what they want, see it happen and stay in charge.

The look comes from a Swedish fairway. A pilot takes you through a buoyed channel, and the marks tell you at a glance where it’s safe: green cones and red cans along the way, a yellow-and-black cardinal mark where you need to take care. Glide works the same way. Setup is a passage across a sea chart that ends in harbour, in daylight. After that Glide gets out of the way and becomes one small bar in deep sea ink. The sea stays as the swell of your voice while it listens, and the marks stay as the way Glide tells you what it’s doing.

None of it is decoration. Every color and mark has a job, and each job always looks the same.

## Rules

Cite these by number in reviews.

1. **One main button per screen.** It’s signal yellow, sits at the bottom right and says what happens next: “Turn on microphone”, not “OK”.
2. **Never a dead end.** Every refusal, wrong click, lost connection and expired key has a screen that says what happened and offers the next step. Setup can always be finished.
3. **Glide picks, people can change it.** Show one recommendation, with “Suggested” on it. Keep the rest one level down. Nobody should have to know what a model is.
4. **Ask only when a mistake would cost something.** Opening, finding, reading and filling in never ask. The question names the action, and the line under it shows exactly what will be sent, moved or paid. Silence means no. An explicit opt-in **Allow everything** switch under **Settings → Ask before** (off by default) lets users disable all checks on their own PC while **Stop** stays one step away.
5. **Anything you can click, you can say,** except approving a payment or a deletion. Anything you can say, you can type. Any visible button can be reached with the keyboard.
6. **Stop is always one step away** while Glide is listening, working, recording or waiting. It’s a red square, like a port can, in the same place every time.
7. **Say where things go.** When a voice, screen, key or message leaves the computer, name who receives it on the same screen.
8. **Whole rows are buttons.** If a row has a switch or a “Turn on”, clicking anywhere on it works, including the circle.
9. **Small until needed.** The bar is 240 by 42. It grows only to show something, and shrinks back.
10. **No raw values.** Colors, text sizes and corners come from the tokens. If none fits, change the tokens in their own commit and say why.
11. **Nothing smaller than 13 px,** nothing below 4.5:1 contrast for words, and no meaning carried by color alone.
12. **Feel native.** Use Windows’ words, corner shapes, menus and keys. Never draw a fake system dialog in the real app.

## Words

Write as if you’re helping a friend who is good at their job and has no interest in computers.

| Do | Don’t |
| --- | --- |
| “Let Glide hear you” | “Grant microphone permission” |
| “Google didn’t accept your key” | “Error 401: invalid credentials” |
| “Not sent. Your message to Sam is still here.” | “Operation cancelled” |
| “Allow” | “Allow once”, “Confirm”, “OK” |

- Headings have at most six words. They say where you are or what happened, with no full stop. Questions keep their question mark.
- One sentence of support, two at most. If it needs three, the screen is doing too much.
- Name the thing, then the way out: “Your server isn’t answering. Check that it’s on and on the same network.”
- Use the names people see in Windows: “this PC”, “tray”, “taskbar”, “Windows Settings”, “Recycle Bin”.
- Buttons are verbs. The quiet choice says what will happen too: “Type instead”, “Don’t send”, “Not now”.
- Sentence case everywhere. Curly quotes. No exclamation marks, no emoji, no “please” and no “oops”.
- Say “Glide”, not “we” or “I”. Only a reply from the AI says “I”.
- Examples come from ordinary life: a budget, a folder of screenshots, a message to Sam. Someone should understand the example in one second.
- Every string goes through `tr()` and needs a translation in [app/i18n.js](app/i18n.js). Leave room for text 40% longer. Names and typed text use `dir="auto"`.

## Foundations

### Color

Glide’s own surfaces are always flat sea ink with fog-white text, in light mode and dark mode, so they’re easy to tell apart from the window underneath. No gradients, glass or glows: a hairline edge and one soft shadow are enough. The colors below are names in [tokens.json](design/tokens.json).

| Use | Token |
| --- | --- |
| Words to read first, then supporting words, then hints | `text`, `text-2`, `text-3` |
| Bar, sheets and menus | `surface-top` to `surface-bottom`. Nearly the same ink, so it reads as flat |
| Fields set into a surface | `well` |
| Quiet buttons and their hover | `fill`, `fill-hover` |
| The main button, the focus ring and every mark on the screen | `primary`, signal yellow, with `on-light` text or edge |
| Switches that are on, a selected menu item | `accent`, starboard green |
| Listening, working, and the field you’re typing in | `beacon` |
| It worked | `ok`, drawn as a starboard cone with a tick |
| It needs you | A cardinal mark, `primary` over `on-light`. Words in `warn` |
| Stop and the recording dot | `port`, with fog-white symbols |
| Recording or destroying, in words | `stop`, always with words |
| Chart paper at the end of setup, and its words | `daylight`, `on-light`, `on-light-2` |

`sea` and `deep` belong to the logo, the microphone button, the voice and the chart. `port` and `starboard` are the saturated mark colors for the chart and the fairway rail. Never put small words on `sea`.

Yellow means go or look here, never danger on its own. A mark that needs you is yellow over black, and always has words. Red is rare on purpose: it’s Stop, recording and destroying. If something is merely off, it says so in amber, and there’s a way to turn it on.

### Type

Use the system font, Segoe UI. It’s already on the computer, covers every language and looks at home.

| Token | Size | Weight | Used for |
| --- | --- | --- | --- |
| `display` | 36 | 640 | One heading per setup screen |
| `title` | 26 | 640 | Practice, the recommended choice |
| `heading` | 17 | 630 | Headings in sheets and cards |
| `lead` | 16 | 400 | The sentence under a display heading |
| `body` | 15 | 400 | Cards in setup |
| `label` | 14 | 400, 600 on buttons | Bar, sheets, settings, menus |
| `caption` | 13 | 400 | Second lines. The smallest allowed |

Headings tighten slightly (−0.012 to −0.026 em). Numbers that change or line up use tabular figures. Keys and addresses use the system monospace font. Water names on the setup chart are set in italics, as on any sea chart. Nothing else is italic.

### Space, corners and depth

Space in steps of 4: `4, 8, 12, 16, 20, 24, 40`. Text in setup starts 72 px from the left. Text in a sheet starts 16 px in.

Corners are small, like the day boards on a mark, and get smaller as things nest: window 8, sheet 8, card 6, tile 6, control 4. Buttons and chips use `pill`, which is 4: a rectangle, not a capsule. These are Windows 11’s corners. They come from the `windows` values in [tokens.json](design/tokens.json), applied by the `.win` class that every Glide window and the prototype carry. Only switches and round status marks use `round`. Don’t write corners by hand.

Glide’s surfaces have a 1 px `line` edge and one soft, offset shadow below. Nothing glows. Nothing inside a surface has its own shadow except the main button and key caps.

### Motion

| Token | Time | Used for |
| --- | --- | --- |
| `quick` | 200 ms | Hover, press, a menu opening |
| `move` | 400 ms | The bar changing width, a switch |
| `arrive` | 700 ms | A setup screen arriving, 70 ms between parts |
| `passage` | 1400 ms | The boat on the fairway rail and the chart between steps |

Everything uses `ease-out`: it starts fast and settles. Nothing bounces, spins for decoration or delays a click. Motion always explains something: where the bar went, how far you’ve sailed, what Glide pressed. The chart is still between steps and only moves when the boat does.

With Reduce Motion on, things appear in place, the boat jumps to its mark, and the voice shape shows level without travelling.

### Icons

Draw icons on a 24 px grid with a 1.8 px rounded line and no fill. Always pair an icon with words, except for these five: microphone, stop, back, close and settings. Those still need an accessible name.

The logo is a sail on sea ink: a fog-white mainsail, a signal-yellow jib and a swell below. It comes from [assets/icon.svg](assets/icon.svg), which also makes the tray icon. Don’t redraw it.

Status marks are sea marks, and the shape carries the meaning: a turning beacon is working, a starboard cone is done, a cardinal mark is waiting for you, an empty circle is not yet.

## Accessibility

A screen isn’t finished until all of this is true.

- Every control has a role, a name and a visible focus outline (2 px `primary`, 3 px away).
- Tab follows reading order. Return presses the main button, except in an approval, where focus starts on the way out. Escape closes the top layer, and during a task it stops Glide.
- Changes of state are announced politely: “Listening”, “Working”, “Done”, the question, the reply. Progress isn’t announced more than once every few seconds.
- Click targets are at least 30 px high in the bar and 38 px in setup.
- With transparency effects off, or a contrast theme on, the gradient becomes `surface-solid` and blur goes away.
- At 200% text size, sheets grow downward and scroll. Nothing is cut off.
- Dragging always has another way.
- Sound is never the only signal.

## On Windows

Glide is made for Windows 11 and also runs on Windows 10.

| | Windows |
| --- | --- |
| Lives in | Tray, taskbar or both |
| Setup closes with | Square ×, top right |
| Shortcut | Ctrl + Space |
| Microphone | No prompt. A switch in Windows Settings → Privacy & security → Microphone |
| Seeing and clicking | No permission. Windows protects windows that run as administrator, so Glide hands that step over |
| Menus | Glide’s own menu, from the tray and the taskbar |

The Windows Settings page in the prototype only shows what people will see. Never redraw it in the app.

## Change something

This works the same for a person or an agent.

1. **Find it.** Look in [SCREENS.md](design/SCREENS.md) for the picture and its name, then in [FLOWS.md](design/FLOWS.md) for what comes before and after.
2. **Reuse first.** Build from [COMPONENTS.md](design/COMPONENTS.md). A new component needs a reason the existing ones don’t cover.
3. **Draw it in the prototype.** Edit `design/prototype.html`. For a new screen, add a line to `SCREENS`: a name, a title, one sentence on why it’s there and a function that opens it. Include the screens for “no”, “not now” and “it failed”.
4. **Explain it.** Add the new name to FLOWS.md. If a component changed, update its entry in COMPONENTS.md.
5. **Build the files.** Run `npm run design`, then `npm run design:screens -- <name>` to photograph it. Look at the picture.
6. **Build it in the app** with the names from `app/tokens.css`. Match the picture.
7. **Run `npm run check`** and put before and after pictures in the pull request.

Changing a rule or token needs its own pull request. Say what it fixes, and update the decision list below.

### What the tests check

[test/design.test.js](test/design.test.js) fails when:

- `app/tokens.css`, the prototype or SCREENS.md don’t match their sources
- a screen has no picture, no reason or no place in FLOWS.md
- a component in COMPONENTS.md no longer exists in the prototype
- a color pair falls below its contrast, or a text size below 13 px
- an app style file gains a raw color, text size or corner. [legacy.json](design/legacy.json) holds the number each older file may still have. It can only go down

Tests can’t judge whether a screen is clear. Reviewers do, with the rules above.

## The audit behind this

Checked in December 2026 against the earlier app and the first version of this prototype.

| Found | Now |
| --- | --- |
| Voice didn’t work until you installed Whisper yourself | Speech is included. Setup proves it works before asking for anything else |
| Setup asked people to choose between AI connections they’d never heard of | One recommendation and three alternatives |
| Nearly every click needed approval, so people would stop reading | Asks only when a mistake would cost something |
| While waiting for approval, Glide stopped listening | Say “Allow” or the other button |
| “No” at a system prompt left people stuck | Every refusal has its own way back |
| A 360 by 62 bar covered what people were working on | 240 by 42, wider only when you point at it |
| Only in the tray | People choose the tray, the taskbar or both |
| 18 text sizes and 26 corner sizes | 7 and 7, from the tokens |
| White text on two blues that were too light to read | One darker `accent` for anything with words |
| Glide looked like the project it was forked from: night sky, mountains, clouds, white pill buttons | Its own world: a buoyed fairway in sea ink, with colors that each have one job |
| Text at 11 and 12 px | 13 px or larger |
| Menus offered “Start listening” while already busy, or with the microphone off | Menus show only what works now, and put the fix first |
| “Change” three times in a row in Settings | The whole row opens, and shows its current value |
| A power bill as the example, which needed explaining | A budget spreadsheet in a browser |

## Decisions

| Decision | Why |
| --- | --- |
| ChatGPT is the recommended AI | Most people already have an account, and there’s no key to find |
| Speech turns into text on the computer by default | Private, free and works with every AI. Live models can hear you directly if you choose one |
| Google keys start with Gemini 4 Live | It follows the screen as you talk. Setup says your voice goes to Google |
| OpenAI, OpenRouter and Vercel keys start with GPT-6.1 Terra | Sees the screen well and answers quickly |
| On-device AI starts with Qwen3-VL 2B | Small enough for most computers. Larger ones are in Settings |
| Your own server is a main choice, not an advanced one | People who run one look for it first |
| Glide asks before moving, sending, buying, deleting, sharing or recording, and not for normal clicks and typing | People stop reading questions they see all day. “Every click and keystroke”, “Never” and opt-in “Allow everything” are in Settings |
| Paying and deleting need a click or a key | A video playing on the computer could say “Allow” |
| The button says “Allow” | “Allow once” suggests there’s a hidden “always” |
| Glide waits 24 seconds, then cancels | Nobody should come back to find something was sent |
| Practice happens on the real desktop | Dark mode and tidying screenshots are useful, and easy to undo |
| Glide never restarts by itself to update | It could be in the middle of something |
| Updates are on for everyone, after one message that names GitHub | Most people never look for one, and a notification is easy to miss. Nobody should learn later that Glide contacted someone |
| A waiting update installs when Glide quits | Nobody has to do anything, and nothing gets interrupted |
| The look is a Swedish fairway, not a sky | Glide needed its own identity. Sea marks give every state a shape people already read, and the people Glide is for know them |
| Glide’s surfaces stay dark ink in daylight | They float over white spreadsheets and pages. Ink is easy to tell apart from any window |
| The main button is signal yellow | It’s the color you steer by, and it doesn’t pretend to be part of the window behind it |
| Stop is a red square | Red is Stop everywhere, and the square shape works without color |
| Marks on the screen are yellow edged with ink | They stay clear on light and dark pages, and match the cardinal mark that means “look here” |
| Setup sails into harbour | Progress reads as a passage that ends somewhere safe, instead of “Step 3 of 7” |

## What’s built

| Part | In the app today | Still needed |
| --- | --- | --- |
| The fairway look, on every screen | Yes | Test on real Windows desktops |
| Built-in speech | Yes | Test on a real Windows PC |
| Setup with voice first and practice | Yes | – |
| Approval by voice | Yes | – |
| Asking only when it matters | Yes | – |
| ChatGPT connector installed for you | Yes | Test on a computer that never had it |
| Private AI on this computer | Yes | Measure on a Windows PC without a graphics card |
| GPT-6.1 Terra, Gemini and others with a key | Yes | – |
| Your own server on the home network | Yes | – |
| Tray and taskbar choice | Yes | Test on Windows |
| Pointer, box, underline and numbers | Yes | – |
| [Cursor](design/COMPONENTS.md#cursor) and [highlight ring](design/COMPONENTS.md#highlight-ring) | No | The app uses the pointer mark for both |
| Keys encrypted on the computer | Yes | – |

Update this table in the same pull request that builds something.
