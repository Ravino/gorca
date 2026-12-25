# gorca command reference

This reference lists the **gorca commands** you can bind in the key map and invoke in learn mode, and the **`gorca` command-line interface**. It is generated from the command table in `crates/gorca-core/src/commands/table.rs` and the English and Russian message catalogs (`crates/gorca-i18n/catalog/{en,ru}/commands.msg`) so the command names, contexts, runtime requirements and descriptions match the build. The `gorca --help` output is also rendered as the `gorca(1)` manual page in the Debian package.

Every gorca command has a stable dotted identifier such as `speech.stop` or `browse.gist`. Commands added after 0.5 start unbound unless they are part of the shipped quick-access set; bind any command in `gorca.toml` under `[keymap.<context>]` or with `gorca ctl commands bind <context> <chord> <command>`. The allowed contexts are `global`, `focus`, `browse`, `review`, `chooser`, `prompt` and `map`. Pressing a command's chord in a context that does not allow it is refused; a command whose runtime requirement is not met answers with its boundary message instead of acting. The Russian description is the catalog string spoken in learn mode when the UI language is Russian.

> **Status note (schema 13 defaults).** The command table contains 356 commands; 355 are implemented and 1 is declared as planned in release builds (`debug.explain_last`, implemented in dev builds only; inert and learn mode says "not available yet" in release). The planned commands are listed with **planned** in the State column. The implemented preview layers (`experimental.*`), plugins, virtual actions and synthetic structures are on by default from schema 13 and restart-scoped, each with a `false` kill-switch; `experimental.learned_weights` stays off because no qualified pack is bundled. In all four presets the quick-access commands are bound in `[keymap.focus]`, `[keymap.browse]` and `[keymap.review]`: `gorca+alt+c` `info.coverage`, `gorca+alt+l` `browse.coverage_list`, `gorca+alt+a` `browse.coverage_alternative`, `gorca+alt+r` `browse.related`, `gorca+alt+s` `info.suggestions`, `gorca+alt+e` `browse.experience_map`, `gorca+alt+g` `browse.gist`, `gorca+alt+n` `notifications.list`, `gorca+alt+h` `input.command_list`, `gorca+alt+o` `onboarding.start`, `gorca+alt+x` `experience.reset`, `gorca+alt+shift+m` `map.open` and `gorca+alt+shift+s` `map.source`; `gorca+alt+m` opens `browse.map` in focus, browse and review. Map navigation has defaults in `[keymap.map]`. The onboarding commands (`onboarding.start`, `onboarding.reset`, `onboarding.status`) are implemented in 0.9d3.

## Command-line interface (`gorca`)

The daemon binary is also the administrative CLI. A bare `gorca [OPTIONS]` starts the screen reader; subcommands run a bounded action and exit. `gorca --help` prints the same list with option descriptions, and the Debian package installs it as `gorca(1)`.

| Command | Purpose |
|---|---|
| `gorca [OPTIONS]` | Start the screen reader daemon. Used by the systemd user unit; normal stop/start is `systemctl --user stop\|start gorca.service` or the Super+Alt+G toggle. |
| `gorca config check [PATH]` | Report problems in a settings file (exit 1 if any). |
| `gorca config defaults` | Print the default settings. |
| `gorca config print-default` | Print every setting with its default and a comment (the `docs/config-reference.md` defaults block is this output). |
| `gorca settings [page]` | Open the GTK4 settings window through the Shell helper, falling back to `gorca-settings`. |
| `gorca ctl <subcommand>` | Control the running daemon over `org.gorca.Control1` (`status`, `get`, `set`, `save`, `revert`, `dirty`, `layers`, `commands list\|bind\|unbind`, `dict`, `symbols`, `extensions`, `--json`). See the configuration reference. |
| `gorca plugin list [--json]` | List local add-ons and their state. |
| `gorca plugin info ID\|DIR` | Review an add-on: hosts, permissions, digest. |
| `gorca plugin install DIR` | Copy an add-on into `~/.local/share/gorca/plugins` (never trusts it). |
| `gorca plugin trust ID [--digest HEX --yes] [--consent act]` | Show the review, ask you to type the id, record the digest. |
| `gorca plugin untrust\|enable\|disable\|remove ID` | Manage a local add-on. |
| `gorca plugin check ID\|DIR` | Validate the package and check it links against this gorca. |
| `gorca plugin digest DIR` | Print the package digest. |
| `gorca plugin sdk --out DIR` | Write the plugin SDK (WIT, codes, manifest schema). |
| `gorca plugin new ID --site URL_PATTERN \| --app SELECTOR [--out DIR]` | Scaffold a standalone plugin project. |
| `gorca plugin build [DIR] [--install] [--trust]` | Build the component, assemble and check the package. |
| `gorca plugin pins` | Print the compiled-in first-party plugin pins. |
| `gorca diag [--out PATH] [--no-journal]` | Write a local, redacted diagnostics bundle. |
| `gorca input list` | List input profiles (key, mode, verified or not). |
| `gorca input reset <key>` / `gorca input reset --all` | Remove the input profile of a site origin or app identity / every input profile. |
| `gorca dict list [--file PATH]` | List pronunciation dictionary rules. |
| `gorca dict check [PATH]` | Parse and silence-guard diagnostics (exit 1 on errors). |
| `gorca dict add --file PATH --match KIND --pattern P --replace R [--case] [--lang TAG]` | Add a dictionary rule. |
| `gorca dict remove --file PATH RULE_ID\|PATTERN` | Remove a dictionary rule. |
| `gorca dict import --format nvda\|orca --into TARGET FILE` | Import rules from NVDA or Orca. |
| `gorca dict export --format nvda\|orca --from TARGET [--out FILE]` | Export rules to NVDA or Orca. |
| `gorca dict preview --text TEXT [--lang TAG] [--punct LEVEL] [--file PATH]...` | Preview rule application; targets are `default`, `voice:<id>`, `profile:<id>` and `symbols:<tag>`. |
| `gorca safe-mode status\|on\|off` | Show or set the safe-mode marker. |
| `gorca weights verify [PATH] [--json]` | Verify a `gorca.weights.v1` or `gorca.weights.v2` pack and print metadata only (the actual pack format is reported; tensor values are never printed). |
| `gorca takeover enable\|disable\|status` | Enable or disable takeover of the GNOME screen-reader autostart switch for this user; `status` shows marker, mode (system/portable), dispatcher, diversion and autostart files. |
| `gorca import-orca [--dry-run] [--yes]` | Read Orca 48.1 settings JSON read-only and report (`--dry-run`) or apply (`--yes`) the supported subset; never modifies Orca files. |
| `gorca tutorial` | Start the first-run onboarding tutorial (same as `gorca onboarding start`). The tutorial begins at the Language step; if the daemon is already running, restart gorca to pick it up. |
| `gorca onboarding start\|reset\|status` | `start` sets the tutorial state to `language` (restart gorca if it is running); `reset` returns to `not_started` and clears choices (the Orca import marker and `last_version` are kept); `status` prints `state`, `last_version`, `imported_from` and `path`, plus diagnostics for a corrupt file (read-only). |
| `gorca help [topic]` | Print a local user-guide page in the UI language (HTML when `gorca-doc` is installed, Markdown in a source tree). Aliases: `tutorial`/`onboarding`/`switch`/`takeover`/`orca`/`import` → `getting-started`, `quick`/`reference` → `quick-reference`. `gorca help` with no topic prints the guide index page; `gorca help topics` lists available topics. |
| `gorca doctor` | Read-only check: `pending_restart` (another running gorca executes an older or unlinked binary), `pin_mismatch` (unpinned or digest-mismatched first-party add-on), warnings for an old `/usr/local/bin/gorca`, user units shadowing the system units, or duplicate Shell extension copies. `version` and `diagnostics = gorca diag` are always printed; it never signals or stops anything. |
| `gorca debug graph-export [--scope ...] [--format jsonl] [--out PATH] [--fixture PATH] [--max-nodes N] [--state-dir DIR]` | Write a read-only graph snapshot as JSONL. |
| `gorca debug field-export [--scope ...] [--format jsonl] [--out PATH] [--fixture PATH] [--max-nodes N] [--state-dir DIR]` | Write a read-only, text-free presentation field (`gorca.field.v1`) as deterministic JSONL. |
| `gorca debug content-export --fixture PATH [--scope ...] [--format jsonl] [--out PATH] [--max-nodes N] [--state-dir DIR] [--include-eval]` | Write a fixture-only, text-free content export (`gorca.content.v1`) as deterministic JSONL. |

### Daemon options

Options are listed in full by `gorca --help` and in `gorca(1)`. The everyday options are `--speech=auto|voicego|ssip`, `--config=PATH`, `--state-dir=PATH`, `--weights-pack=PATH`, `--safe-mode`, `--no-keyboard`, `--no-pointer`, `--no-cues`, `--impersonate-orca`, `--no-enable`, `--ext-dir=DIR`, `--shell-policy=auto|native`, `--terminal-policy=auto|native`, `--topology=auto|single|lanes|lanes-rt`, `--cpu-disable=LIST` and `--topology-report=PATH`. Environment variables and the full option semantics are documented in [`docs/config-reference.md`](../config-reference.md) and `docs/platform/supervision.md`.

Automatic onboarding is controlled by `GORCA_ONBOARDING`: `GORCA_ONBOARDING=0` (also `off`, `false`, `no`) disables it and writes no state; `GORCA_ONBOARDING=1` (also `on`, `true`, `yes`) forces it on even in a private session. With no value set, a private session (`GORCA_PRIVATE_SESSION=1`, used by tests) stays quiet, and safe mode (`--safe-mode` or `GORCA_SAFE_MODE=1`) never starts onboarding. `gorca help` searches `GORCA_DOC_DIR`, then the installed `gorca-doc` directories and source-tree paths.

## gorca commands by area

Columns: **Command** is the stable id used in `[keymap.*]`, `gorca ctl commands bind` and learn mode; **English** and **Russian** are the catalog descriptions; **Contexts** lists the contexts where the command may be bound; **Requires** names the runtime gate when the command is only grabbed while an experimental feature is effective; **State** is `implemented` unless marked `planned`.

### Speech

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `speech.stop` | stop speech | остановить речь | all contexts | — | implemented |
| `speech.pause_toggle` | pause or resume speech | приостановить или продолжить речь | all contexts | — | implemented |
| `speech.mode_cycle` | turn speech on or off | включить или выключить речь | all contexts | — | implemented |
| `speech.repeat_last` | repeat the last spoken text | повторить последнюю произнесённую фразу | all contexts | — | implemented |
| `speech.ring_next` | select the next voice setting | выбрать следующий параметр голоса | all contexts | — | implemented |
| `speech.ring_prev` | select the previous voice setting | выбрать предыдущий параметр голоса | all contexts | — | implemented |
| `speech.ring_inc` | increase the selected voice setting | увеличить выбранный параметр голоса | all contexts | — | implemented |
| `speech.ring_dec` | decrease the selected voice setting | уменьшить выбранный параметр голоса | all contexts | — | implemented |
| `speech.ring_inc_large` | increase the selected voice setting by a large step | увеличить выбранный параметр голоса большим шагом | all contexts | — | implemented |
| `speech.ring_dec_large` | decrease the selected voice setting by a large step | уменьшить выбранный параметр голоса большим шагом | all contexts | — | implemented |
| `speech.rate_up` | increase speech rate | увеличить скорость речи | all contexts | — | implemented |
| `speech.rate_down` | decrease speech rate | уменьшить скорость речи | all contexts | — | implemented |
| `speech.pitch_up` | increase speech pitch | повысить тон речи | all contexts | — | implemented |
| `speech.pitch_down` | decrease speech pitch | понизить тон речи | all contexts | — | implemented |
| `speech.volume_up` | increase speech volume | увеличить громкость речи | all contexts | — | implemented |
| `speech.volume_down` | decrease speech volume | уменьшить громкость речи | all contexts | — | implemented |
| `speech.copy_last` | copy the last spoken text | скопировать последнюю произнесённую фразу | all contexts | — | implemented |
| `speech.punctuation_cycle` | cycle the punctuation level | переключить уровень пунктуации | all contexts | — | implemented |
| `speech.history_prev` | read the previous spoken text from the speech history | прочитать предыдущую фразу из истории речи | all contexts | — | implemented |
| `speech.history_next` | read the next spoken text from the speech history | прочитать следующую фразу из истории речи | all contexts | — | implemented |
| `speech.dictionaries_toggle` | turn pronunciation dictionaries on or off | включить или выключить словари произношения | all contexts | — | implemented |
| `speech.history_list` | show the speech history | показать историю речи | all contexts | — | implemented |

### Information and where-am-I

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `info.where_am_i` | report the focused object and its surroundings; twice for details, three times to spell the name | сообщить о текущем объекте и его окружении; дважды: подробности, трижды: произнести название по буквам | all contexts | — | implemented |
| `info.window_title` | report the window title; twice to spell it | сообщить заголовок окна; дважды: произнести по буквам | all contexts | — | implemented |
| `info.time_date` | report the time; twice for the date | сообщить время; дважды: дату | all contexts | — | implemented |
| `info.current_line` | report the current line | сообщить текущую строку | all contexts | — | implemented |
| `info.selection` | report the selected text | сообщить выделенный текст | all contexts | — | implemented |
| `info.formatting` | report text formatting | сообщить форматирование текста | all contexts | — | implemented |
| `info.status_bar` | report the status bar | сообщить строку состояния | all contexts | — | implemented |
| `info.read_window` | read the whole window | прочитать всё окно | all contexts | — | implemented |
| `info.battery` | report the battery state | сообщить состояние батареи | all contexts | — | implemented |
| `info.focus_shortcut` | report the shortcut of the focused object | сообщить сочетание клавиш текущего объекта | all contexts | — | implemented |
| `info.clipboard` | report the clipboard text | сообщить текст в буфере обмена | all contexts | — | implemented |
| `info.link_destination` | report the link destination | сообщить адрес ссылки | all contexts | — | implemented |
| `info.details` | report details of the object | сообщить подробности об объекте | all contexts | — | implemented |
| `info.caret_where` | report the caret or focus location; twice: add the surface | сообщить положение курсора ввода или фокуса; дважды: добавить поверхность | all contexts | — | implemented |
| `info.coverage` | report coverage of the current scope; twice for role classes and the nearest covered alternative (requires experimental.representation) | сообщить покрытие текущей области; дважды: классы требований и ближайшую покрытую альтернативу (нужно experimental.representation) | focus, browse, review | experimental.representation | implemented |
| `info.suggestions` | show context navigation suggestions | показать подсказки навигации для текущего контекста | focus, browse, review | — | implemented |

### Echo

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `echo.typed_chars_toggle` | toggle speaking typed characters | включить или выключить озвучивание вводимых символов | all contexts | — | implemented |
| `echo.typed_words_toggle` | toggle speaking typed words | включить или выключить озвучивание вводимых слов | all contexts | — | implemented |
| `echo.command_keys_toggle` | toggle speaking command keys | включить или выключить озвучивание командных клавиш | all contexts | — | implemented |

### Reporting, notice toggles and hints

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `report.position_cycle` | cycle when item positions are spoken: off, on focus, always | переключить озвучивание номеров элементов: выключено, при фокусе, всегда | all contexts | — | implemented |
| `report.list_item_count_toggle` | toggle speaking the item count of a list | включить или выключить озвучивание числа элементов списка | all contexts | — | implemented |
| `report.restart_toggle` | cycle restart announcements: off, once, always | переключить сообщения о перезапуске: выкл, один раз, всегда | all contexts | — | implemented |
| `report.safe_mode_toggle` | toggle safe mode announcements | переключить сообщения о безопасном режиме | all contexts | — | implemented |
| `report.diagnostics_toggle` | toggle diagnostics announcements | переключить сообщения о диагностике | all contexts | — | implemented |
| `report.indentation_cycle` | cycle indentation reporting: off, speech, tones, both | переключить сообщения об отступах: выкл, речью, тонами, речью и тонами | all contexts | — | implemented |
| `report.progress_cycle` | cycle progress reporting: off, speech, tone, both | переключить сообщения о выполнении: выкл, речью, тоном, речью и тоном | all contexts | — | implemented |
| `report.actions_hint_cycle` | cycle the actions hint: word, cue, off | переключить подсказку о действиях: слова, звук, выкл | all contexts | — | implemented |
| `report.virtual_buttons_toggle` | turn virtual buttons on or off | включить или выключить виртуальные кнопки | all contexts | — | implemented |
| `report.synthetic_structure_toggle` | turn add-on structure containers on or off | включить или выключить контейнеры структуры дополнений | all contexts | — | implemented |
| `report.chooser_status_toggle` | toggle chooser status announcements | переключить сообщения о состоянии списка | all contexts | — | implemented |
| `report.chooser_timeout_toggle` | toggle chooser timeout announcements | переключить сообщения о тайм-ауте списка | all contexts | — | implemented |
| `report.find_wrap_toggle` | toggle find wrap announcements | переключить сообщения о переходе поиска по кругу | all contexts | — | implemented |
| `report.find_count_toggle` | toggle find match count announcements | переключить сообщения о числе совпадений | all contexts | — | implemented |
| `report.review_follows_toggle` | toggle review follows announcements | переключить сообщения о следовании просмотра | all contexts | — | implemented |
| `report.review_marks_toggle` | toggle review mark announcements | переключить сообщения о метке копирования | all contexts | — | implemented |
| `report.suggestions_adaptive_toggle` | toggle adaptive suggestions announcement | переключить сообщение об адаптивных подсказках | all contexts | — | implemented |
| `report.map_fallback_toggle` | toggle map fallback announcement | переключить сообщение о замене карты | all contexts | — | implemented |
| `report.map_partial_toggle` | toggle partial map announcement | переключить сообщение о неполной карте | all contexts | — | implemented |
| `report.experience_reset_toggle` | toggle experience reset confirmation | переключить подтверждение сброса опыта | all contexts | — | implemented |
| `report.experience_unavailable_toggle` | toggle experience unavailable announcement | переключить сообщение о недоступности опыта | all contexts | — | implemented |
| `report.map_cell_toggle` | toggle map cell member announcement | переключить сообщение о сводке ячейки карты | all contexts | — | implemented |

### Verbosity

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `verbosity.cycle` | cycle the verbosity level | переключить уровень подробности | all contexts | — | implemented |

### Text and typing

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `text.say_all` | read from here to the end | читать отсюда до конца | all contexts | — | implemented |
| `text.say_char` | report the current character | сообщить текущий символ | all contexts | — | implemented |
| `text.say_word` | report the current word | сообщить текущее слово | all contexts | — | implemented |
| `text.say_line` | report the current line | сообщить текущую строку | all contexts | — | implemented |
| `text.spell_char` | spell the current character | произнести текущий символ по буквам | all contexts | — | implemented |
| `text.spell_word` | spell the current word | произнести текущее слово по буквам | all contexts | — | implemented |
| `text.spell_line` | spell the current line | произнести текущую строку по буквам | all contexts | — | implemented |

### Review mode

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `review.prev_line` | move the review cursor to the previous line | переместить курсор просмотра на предыдущую строку | all contexts | — | implemented |
| `review.cur_line` | report the review line | сообщить строку просмотра | all contexts | — | implemented |
| `review.next_line` | move the review cursor to the next line | переместить курсор просмотра на следующую строку | all contexts | — | implemented |
| `review.prev_word` | move the review cursor to the previous word | переместить курсор просмотра на предыдущее слово | all contexts | — | implemented |
| `review.cur_word` | report the review word | сообщить слово просмотра | all contexts | — | implemented |
| `review.next_word` | move the review cursor to the next word | переместить курсор просмотра на следующее слово | all contexts | — | implemented |
| `review.prev_char` | move the review cursor to the previous character | переместить курсор просмотра на предыдущий символ | all contexts | — | implemented |
| `review.cur_char` | report the review character | сообщить символ просмотра | all contexts | — | implemented |
| `review.next_char` | move the review cursor to the next character | переместить курсор просмотра на следующий символ | all contexts | — | implemented |
| `review.top` | move the review cursor to the top | переместить курсор просмотра в начало | all contexts | — | implemented |
| `review.bottom` | move the review cursor to the bottom | переместить курсор просмотра в конец | all contexts | — | implemented |
| `review.start_of_line` | move the review cursor to the start of the line | переместить курсор просмотра в начало строки | all contexts | — | implemented |
| `review.end_of_line` | move the review cursor to the end of the line | переместить курсор просмотра в конец строки | all contexts | — | implemented |
| `review.prev_page` | move the review cursor up a page | переместить курсор просмотра на страницу вверх | all contexts | — | implemented |
| `review.next_page` | move the review cursor down a page | переместить курсор просмотра на страницу вниз | all contexts | — | implemented |
| `review.say_all` | read from the review cursor | читать от курсора просмотра | all contexts | — | implemented |
| `review.mode_next` | switch to the next review mode | перейти к следующему режиму просмотра | all contexts | — | implemented |
| `review.mode_prev` | switch to the previous review mode | перейти к предыдущему режиму просмотра | all contexts | — | implemented |
| `review.to_focus` | move the review cursor to the focus | переместить курсор просмотра к фокусу | all contexts | — | implemented |
| `review.move_focus` | move the focus to the review cursor | переместить фокус к курсору просмотра | all contexts | — | implemented |
| `review.activate` | activate the object under the review cursor | активировать объект под курсором просмотра | all contexts | — | implemented |
| `review.start_of_selection` | move the review cursor to the start of the selection | переместить курсор просмотра в начало выделения | all contexts | — | implemented |
| `review.end_of_selection` | move the review cursor to the end of the selection | переместить курсор просмотра в конец выделения | all contexts | — | implemented |
| `review.copy_mark` | mark the review start for copying | отметить начало просмотра для копирования | all contexts | — | implemented |
| `review.copy` | copy from the mark to the review cursor | скопировать от отметки до курсора просмотра | all contexts | — | implemented |
| `review.toggle` | turn review mode on or off | включить или выключить режим просмотра | all contexts | — | implemented |
| `review.caret_follows_toggle` | toggle the caret following the review cursor | включить или выключить следование каретки за курсором просмотра | all contexts | — | implemented |
| `review.focus_follows_toggle` | toggle the review cursor following the focus | включить или выключить следование курсора просмотра за фокусом | all contexts | — | implemented |
| `review.simple_toggle` | toggle simple review, which skips layout-only objects | включить или выключить простой просмотр, пропускающий служебные объекты | all contexts | — | implemented |
| `review.above` | move the review cursor to the zone above | переместить курсор просмотра в зону выше | all contexts | — | implemented |
| `review.below` | move the review cursor to the zone below | переместить курсор просмотра в зону ниже | all contexts | — | implemented |
| `review.where` | report the review location; twice: add the surface and page | сообщить положение курсора просмотра; дважды: добавить поверхность и страницу | all contexts | — | implemented |
| `review.to_mark` | move the review cursor to the start mark | переместить курсор просмотра к начальной отметке | all contexts | — | implemented |
| `review.next_surface` | move the review cursor to the next surface | переместить курсор просмотра на следующую поверхность | all contexts | — | implemented |
| `review.prev_surface` | move the review cursor to the previous surface | переместить курсор просмотра на предыдущую поверхность | all contexts | — | implemented |

### Object navigation

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `object.current` | report the current object | сообщить текущий объект | all contexts | — | implemented |
| `object.parent` | move to the parent object | перейти к родительскому объекту | all contexts | — | implemented |
| `object.first_child` | move to the first child object | перейти к первому дочернему объекту | all contexts | — | implemented |
| `object.next` | move to the next object | перейти к следующему объекту | all contexts | — | implemented |
| `object.prev` | move to the previous object | перейти к предыдущему объекту | all contexts | — | implemented |
| `object.next_in_flow` | move to the next object in reading order | перейти к следующему объекту в порядке чтения | all contexts | — | implemented |
| `object.prev_in_flow` | move to the previous object in reading order | перейти к предыдущему объекту в порядке чтения | all contexts | — | implemented |

### Browse mode, find, elements and selection

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `browse.toggle` | toggle between browse mode and focus mode | переключиться между режимом просмотра и режимом фокуса | all contexts | — | implemented |
| `browse.single_letter_toggle` | toggle single letter navigation | включить или выключить навигацию одной буквой | all contexts | — | implemented |
| `browse.elements_list` | list elements of the document | показать список элементов документа | all contexts | — | implemented |
| `browse.find` | find text in the document | найти текст в документе | all contexts | — | implemented |
| `browse.find_next` | find the next match | найти следующее совпадение | all contexts | — | implemented |
| `browse.find_prev` | find the previous match | найти предыдущее совпадение | all contexts | — | implemented |
| `browse.refresh` | refresh the document | обновить документ | all contexts | — | implemented |
| `browse.live_regions_toggle` | toggle live region announcements | включить или выключить объявления динамических областей | all contexts | — | implemented |
| `browse.activate` | activate the object | активировать объект | browse | — | implemented |
| `browse.container_start` | move to the start of the container | перейти в начало контейнера | browse | — | implemented |
| `browse.container_end` | move to the end of the container | перейти в конец контейнера | browse | — | implemented |
| `browse.escape` | return from focus mode to browse mode | вернуться из режима фокуса в режим просмотра | browse | — | implemented |
| `browse.cursor_next_line` | move the virtual cursor to the next line | переместить виртуальный курсор на следующую строку | browse | — | implemented |
| `browse.cursor_prev_line` | move the virtual cursor to the previous line | переместить виртуальный курсор на предыдущую строку | browse | — | implemented |
| `browse.cursor_next_char` | move the virtual cursor to the next character | переместить виртуальный курсор на следующий символ | browse | — | implemented |
| `browse.cursor_prev_char` | move the virtual cursor to the previous character | переместить виртуальный курсор на предыдущий символ | browse | — | implemented |
| `browse.cursor_next_word` | move the virtual cursor to the next word | переместить виртуальный курсор на следующее слово | browse | — | implemented |
| `browse.cursor_prev_word` | move the virtual cursor to the previous word | переместить виртуальный курсор на предыдущее слово | browse | — | implemented |
| `browse.cursor_line_start` | move the virtual cursor to the start of the line | переместить виртуальный курсор в начало строки | browse | — | implemented |
| `browse.cursor_line_end` | move the virtual cursor to the end of the line | переместить виртуальный курсор в конец строки | browse | — | implemented |
| `browse.cursor_top` | move the virtual cursor to the top of the document | переместить виртуальный курсор в начало документа | browse | — | implemented |
| `browse.cursor_bottom` | move the virtual cursor to the bottom of the document | переместить виртуальный курсор в конец документа | browse | — | implemented |
| `browse.cursor_page_up` | move the virtual cursor up one page | переместить виртуальный курсор на страницу вверх | browse | — | implemented |
| `browse.cursor_page_down` | move the virtual cursor down one page | переместить виртуальный курсор на страницу вниз | browse | — | implemented |
| `browse.select_next_char` | extend the selection by a character | расширить выделение на символ | browse | — | implemented |
| `browse.select_prev_char` | shrink or extend the selection back by a character | сократить или расширить выделение назад на символ | browse | — | implemented |
| `browse.select_next_word` | extend the selection by a word | расширить выделение на слово | browse | — | implemented |
| `browse.select_prev_word` | extend the selection back by a word | расширить выделение назад на слово | browse | — | implemented |
| `browse.select_next_line` | extend the selection down a line | расширить выделение вниз на строку | browse | — | implemented |
| `browse.select_prev_line` | extend the selection up a line | расширить выделение вверх на строку | browse | — | implemented |
| `browse.select_line_start` | select to the start of the line | выделить до начала строки | browse | — | implemented |
| `browse.select_line_end` | select to the end of the line | выделить до конца строки | browse | — | implemented |
| `browse.select_top` | select to the start of the document | выделить до начала документа | browse | — | implemented |
| `browse.select_bottom` | select to the end of the document | выделить до конца документа | browse | — | implemented |
| `browse.select_page_up` | select up one page | выделить на страницу вверх | browse | — | implemented |
| `browse.select_page_down` | select down one page | выделить на страницу вниз | browse | — | implemented |
| `browse.select_all` | select the whole document | выделить весь документ | browse | — | implemented |
| `browse.cursor_next_paragraph` | move to the next paragraph | перейти к следующему абзацу | browse | — | implemented |
| `browse.cursor_prev_paragraph` | move to the previous paragraph | перейти к предыдущему абзацу | browse | — | implemented |
| `browse.cursor_next_sentence` | move to the next sentence | перейти к следующему предложению | browse | — | implemented |
| `browse.cursor_prev_sentence` | move to the previous sentence | перейти к предыдущему предложению | browse | — | implemented |
| `browse.tab_next` | focus the next focusable element after the browse cursor | перейти к следующему элементу с фокусом после курсора просмотра | browse | — | implemented |
| `browse.tab_prev` | focus the previous focusable element before the browse cursor | перейти к предыдущему элементу с фокусом перед курсором просмотра | browse | — | implemented |
| `browse.native_selection_toggle` | switch between native selection and virtual selection | переключить нативное и виртуальное выделение | all contexts | — | implemented |
| `browse.save_mode_default` | save the current mode as the default for this application or site | сохранить текущий режим по умолчанию для этого приложения или сайта | all contexts | — | implemented |
| `browse.copy` | copy the selection | скопировать выделение | browse | virtual copy | implemented |
| `browse.copy_as_text` | copy the selection as plain text | скопировать выделение как обычный текст | browse | — | implemented |
| `browse.coverage_list` | list uncovered, partial, unknown and covered nodes in the current scope (requires experimental.representation) | показать непокрытые, частично покрытые, неизвестные и покрытые узлы текущей области (нужно experimental.representation) | focus, browse, review | experimental.representation | implemented |
| `browse.coverage_alternative` | jump to the nearest covered alternative of the current node (requires experimental.representation) | перейти к ближайшей покрытой альтернативе текущего узла (нужно experimental.representation) | focus, browse, review | experimental.representation | implemented |
| `browse.related` | list content related to the current node (requires experimental.representation and experimental.related) | показать связанное содержимое текущего узла (нужны experimental.representation и experimental.related) | focus, browse, review | experimental.representation + related | implemented |
| `browse.gist` | report a gist of the current scope (requires experimental.representation, experimental.related and experimental.summaries) | сообщить краткое содержание текущей области (нужны experimental.representation, experimental.related и experimental.summaries) | focus, browse, review | representation + related + summaries | implemented |
| `browse.map` | show content map cells | показать ячейки карты содержимого | focus, browse, review | representation + semantic_graph + map_surface | implemented |
| `browse.experience_map` | show experience map cells | показать ячейки карты опыта | focus, browse, review | experience + experience_map | implemented |

### Browser quick navigation

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `quicknav.next.heading` | move to the next heading | перейти к следующему заголовку | browse | — | implemented |
| `quicknav.prev.heading` | move to the previous heading | перейти к предыдущему заголовку | browse | — | implemented |
| `quicknav.next.heading1` | move to the next heading1 | перейти к следующему заголовку уровня 1 | browse | — | implemented |
| `quicknav.prev.heading1` | move to the previous heading1 | перейти к предыдущему заголовку уровня 1 | browse | — | implemented |
| `quicknav.next.heading2` | move to the next heading2 | перейти к следующему заголовку уровня 2 | browse | — | implemented |
| `quicknav.prev.heading2` | move to the previous heading2 | перейти к предыдущему заголовку уровня 2 | browse | — | implemented |
| `quicknav.next.heading3` | move to the next heading3 | перейти к следующему заголовку уровня 3 | browse | — | implemented |
| `quicknav.prev.heading3` | move to the previous heading3 | перейти к предыдущему заголовку уровня 3 | browse | — | implemented |
| `quicknav.next.heading4` | move to the next heading4 | перейти к следующему заголовку уровня 4 | browse | — | implemented |
| `quicknav.prev.heading4` | move to the previous heading4 | перейти к предыдущему заголовку уровня 4 | browse | — | implemented |
| `quicknav.next.heading5` | move to the next heading5 | перейти к следующему заголовку уровня 5 | browse | — | implemented |
| `quicknav.prev.heading5` | move to the previous heading5 | перейти к предыдущему заголовку уровня 5 | browse | — | implemented |
| `quicknav.next.heading6` | move to the next heading6 | перейти к следующему заголовку уровня 6 | browse | — | implemented |
| `quicknav.prev.heading6` | move to the previous heading6 | перейти к предыдущему заголовку уровня 6 | browse | — | implemented |
| `quicknav.next.heading7` | move to the next heading7 | перейти к следующему заголовку уровня 7 | browse | — | implemented |
| `quicknav.prev.heading7` | move to the previous heading7 | перейти к предыдущему заголовку уровня 7 | browse | — | implemented |
| `quicknav.next.heading8` | move to the next heading8 | перейти к следующему заголовку уровня 8 | browse | — | implemented |
| `quicknav.prev.heading8` | move to the previous heading8 | перейти к предыдущему заголовку уровня 8 | browse | — | implemented |
| `quicknav.next.heading9` | move to the next heading9 | перейти к следующему заголовку уровня 9 | browse | — | implemented |
| `quicknav.prev.heading9` | move to the previous heading9 | перейти к предыдущему заголовку уровня 9 | browse | — | implemented |
| `quicknav.next.link` | move to the next link | перейти к следующей ссылке | browse | — | implemented |
| `quicknav.prev.link` | move to the previous link | перейти к предыдущей ссылке | browse | — | implemented |
| `quicknav.next.visited` | move to the next visited | перейти к следующей посещённой ссылке | browse | — | implemented |
| `quicknav.prev.visited` | move to the previous visited | перейти к предыдущей посещённой ссылке | browse | — | implemented |
| `quicknav.next.unvisited` | move to the next unvisited | перейти к следующей непосещённой ссылке | browse | — | implemented |
| `quicknav.prev.unvisited` | move to the previous unvisited | перейти к предыдущей непосещённой ссылке | browse | — | implemented |
| `quicknav.next.form_field` | move to the next form field | перейти к следующему полю формы | browse | — | implemented |
| `quicknav.prev.form_field` | move to the previous form field | перейти к предыдущему полю формы | browse | — | implemented |
| `quicknav.next.list` | move to the next list | перейти к следующему списку | browse | — | implemented |
| `quicknav.prev.list` | move to the previous list | перейти к предыдущему списку | browse | — | implemented |
| `quicknav.next.list_item` | move to the next list item | перейти к следующему элементу списка | browse | — | implemented |
| `quicknav.prev.list_item` | move to the previous list item | перейти к предыдущему элементу списка | browse | — | implemented |
| `quicknav.next.button` | move to the next button | перейти к следующей кнопке | browse | — | implemented |
| `quicknav.prev.button` | move to the previous button | перейти к предыдущей кнопке | browse | — | implemented |
| `quicknav.next.edit` | move to the next edit | перейти к следующему полю ввода | browse | — | implemented |
| `quicknav.prev.edit` | move to the previous edit | перейти к предыдущему полю ввода | browse | — | implemented |
| `quicknav.next.frame` | move to the next frame | перейти к следующему фрейму | browse | — | implemented |
| `quicknav.prev.frame` | move to the previous frame | перейти к предыдущему фрейму | browse | — | implemented |
| `quicknav.next.separator` | move to the next separator | перейти к следующему разделителю | browse | — | implemented |
| `quicknav.prev.separator` | move to the previous separator | перейти к предыдущему разделителю | browse | — | implemented |
| `quicknav.next.radio` | move to the next radio | перейти к следующей радиокнопке | browse | — | implemented |
| `quicknav.prev.radio` | move to the previous radio | перейти к предыдущей радиокнопке | browse | — | implemented |
| `quicknav.next.combobox` | move to the next combobox | перейти к следующему комбинированному списку | browse | — | implemented |
| `quicknav.prev.combobox` | move to the previous combobox | перейти к предыдущему комбинированному списку | browse | — | implemented |
| `quicknav.next.checkbox` | move to the next checkbox | перейти к следующему флажку | browse | — | implemented |
| `quicknav.prev.checkbox` | move to the previous checkbox | перейти к предыдущему флажку | browse | — | implemented |
| `quicknav.next.graphic` | move to the next graphic | перейти к следующему изображению | browse | — | implemented |
| `quicknav.prev.graphic` | move to the previous graphic | перейти к предыдущему изображению | browse | — | implemented |
| `quicknav.next.blockquote` | move to the next blockquote | перейти к следующей цитате | browse | — | implemented |
| `quicknav.prev.blockquote` | move to the previous blockquote | перейти к предыдущей цитате | browse | — | implemented |
| `quicknav.next.not_link_block` | move to the next not link block | перейти к следующему блоку текста без ссылок | browse | — | implemented |
| `quicknav.prev.not_link_block` | move to the previous not link block | перейти к предыдущему блоку текста без ссылок | browse | — | implemented |
| `quicknav.next.landmark` | move to the next landmark | перейти к следующему ориентиру | browse | — | implemented |
| `quicknav.prev.landmark` | move to the previous landmark | перейти к предыдущему ориентиру | browse | — | implemented |
| `quicknav.next.embedded` | move to the next embedded | перейти к следующему встроенному объекту | browse | — | implemented |
| `quicknav.prev.embedded` | move to the previous embedded | перейти к предыдущему встроенному объекту | browse | — | implemented |
| `quicknav.next.annotation` | move to the next annotation | перейти к следующей аннотации | browse | — | implemented |
| `quicknav.prev.annotation` | move to the previous annotation | перейти к предыдущей аннотации | browse | — | implemented |
| `quicknav.next.error` | move to the next error | перейти к следующей ошибке | browse | — | implemented |
| `quicknav.prev.error` | move to the previous error | перейти к предыдущей ошибке | browse | — | implemented |
| `quicknav.next.paragraph` | move to the next paragraph | перейти к следующему абзацу | browse | — | implemented |
| `quicknav.prev.paragraph` | move to the previous paragraph | перейти к предыдущему абзацу | browse | — | implemented |
| `quicknav.next.table` | move to the next table | перейти к следующей таблице | browse | — | implemented |
| `quicknav.prev.table` | move to the previous table | перейти к предыдущей таблице | browse | — | implemented |
| `quicknav.next.clickable` | move to the next clickable | перейти к следующему элементу с действием по щелчку | browse | — | implemented |
| `quicknav.prev.clickable` | move to the previous clickable | перейти к предыдущему элементу с действием по щелчку | browse | — | implemented |
| `quicknav.next.slider` | move to the next slider | перейти к следующему ползунку | browse | — | implemented |
| `quicknav.prev.slider` | move to the previous slider | перейти к предыдущему ползунку | browse | — | implemented |
| `quicknav.next.article` | move to the next article | перейти к следующей статье | browse | — | implemented |
| `quicknav.prev.article` | move to the previous article | перейти к предыдущей статье | browse | — | implemented |
| `quicknav.next.grouping` | move to the next grouping | перейти к следующей группе | browse | — | implemented |
| `quicknav.prev.grouping` | move to the previous grouping | перейти к предыдущей группе | browse | — | implemented |
| `quicknav.next.tab` | move to the next tab | перейти к следующей вкладке | browse | — | implemented |
| `quicknav.prev.tab` | move to the previous tab | перейти к предыдущей вкладке | browse | — | implemented |
| `quicknav.next.figure` | move to the next figure | перейти к следующей иллюстрации | browse | — | implemented |
| `quicknav.prev.figure` | move to the previous figure | перейти к предыдущей иллюстрации | browse | — | implemented |
| `quicknav.next.menu_item` | move to the next menu item | перейти к следующему пункту меню | browse | — | implemented |
| `quicknav.prev.menu_item` | move to the previous menu item | перейти к предыдущему пункту меню | browse | — | implemented |
| `quicknav.next.toggle_button` | move to the next toggle button | перейти к следующей кнопке-переключателю | browse | — | implemented |
| `quicknav.prev.toggle_button` | move to the previous toggle button | перейти к предыдущей кнопке-переключателю | browse | — | implemented |
| `quicknav.next.progress_bar` | move to the next progress bar | перейти к следующему индикатору выполнения | browse | — | implemented |
| `quicknav.prev.progress_bar` | move to the previous progress bar | перейти к предыдущему индикатору выполнения | browse | — | implemented |
| `quicknav.next.math` | move to the next math | перейти к следующей формуле | browse | — | implemented |
| `quicknav.prev.math` | move to the previous math | перейти к предыдущей формуле | browse | — | implemented |
| `quicknav.next.live_region` | move to the next live region | перейти к следующей динамической области | browse | — | implemented |
| `quicknav.prev.live_region` | move to the previous live region | перейти к предыдущей динамической области | browse | — | implemented |
| `quicknav.next.last_live_region` | move to the next last live region | перейти к следующей последней динамической области | browse | — | implemented |
| `quicknav.prev.last_live_region` | move to the previous last live region | перейти к предыдущей последней динамической области | browse | — | implemented |
| `quicknav.next.same_style` | move to the next same style | перейти к следующему тексту того же стиля | browse | — | implemented |
| `quicknav.prev.same_style` | move to the previous same style | перейти к предыдущему тексту того же стиля | browse | — | implemented |
| `quicknav.next.different_style` | move to the next different style | перейти к следующему тексту другого стиля | browse | — | implemented |
| `quicknav.prev.different_style` | move to the previous different style | перейти к предыдущему тексту другого стиля | browse | — | implemented |
| `quicknav.next.reference` | move to the next reference | перейти к следующей сноске | browse | — | implemented |
| `quicknav.prev.reference` | move to the previous reference | перейти к предыдущей сноске | browse | — | implemented |

### Table navigation

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `table.next_row` | table: next row | таблица: следующая строка | browse | — | implemented |
| `table.prev_row` | table: previous row | таблица: предыдущая строка | browse | — | implemented |
| `table.next_column` | table: next column | таблица: следующий столбец | browse | — | implemented |
| `table.prev_column` | table: previous column | таблица: предыдущий столбец | browse | — | implemented |
| `table.first_row` | table: first row | таблица: первая строка | browse | — | implemented |
| `table.last_row` | table: last row | таблица: последняя строка | browse | — | implemented |
| `table.first_column` | table: first column | таблица: первый столбец | browse | — | implemented |
| `table.last_column` | table: last column | таблица: последний столбец | browse | — | implemented |
| `table.say_row` | table: read the row | таблица: прочитать строку | browse | — | implemented |
| `table.say_column` | table: read the column | таблица: прочитать столбец | browse | — | implemented |
| `table.say_all_row` | table: read all of the row | таблица: прочитать всю строку | browse | — | implemented |
| `table.say_all_column` | table: read all of the column | таблица: прочитать весь столбец | browse | — | implemented |

### Chooser and lists

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `chooser.next` | next item | следующий элемент | chooser | — | implemented |
| `chooser.prev` | previous item | предыдущий элемент | chooser | — | implemented |
| `chooser.page_down` | next page of items | следующая страница элементов | chooser | — | implemented |
| `chooser.page_up` | previous page of items | предыдущая страница элементов | chooser | — | implemented |
| `chooser.first` | first item | первый элемент | chooser | — | implemented |
| `chooser.last` | last item | последний элемент | chooser | — | implemented |
| `chooser.category_next` | next category | следующая категория | chooser | — | implemented |
| `chooser.category_prev` | previous category | предыдущая категория | chooser | — | implemented |
| `chooser.activate` | activate the selected item | выполнить действие выбранного элемента | chooser | — | implemented |
| `chooser.activate_secondary` | run the secondary action of the selected item | выполнить дополнительное действие выбранного элемента | chooser | — | implemented |
| `chooser.backspace` | delete the last filter character | удалить последний символ фильтра | chooser | — | implemented |
| `chooser.delete_word` | delete the last filter word | удалить последнее слово фильтра | chooser | — | implemented |
| `chooser.clear_filter` | clear the filter | очистить фильтр | chooser | — | implemented |

### Prompt

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `prompt.history_prev` | previous prompt from history | предыдущий запрос из истории | prompt | — | implemented |
| `prompt.history_next` | next prompt from history | следующий запрос из истории | prompt | — | implemented |
| `prompt.cursor_left` | move the caret left | переместить курсор влево | prompt | — | implemented |
| `prompt.cursor_right` | move the caret right | переместить курсор вправо | prompt | — | implemented |
| `prompt.cursor_home` | move the caret to the start | переместить курсор в начало | prompt | — | implemented |
| `prompt.cursor_end` | move the caret to the end | переместить курсор в конец | prompt | — | implemented |
| `prompt.backspace` | delete the character before the caret | удалить символ перед курсором | prompt | — | implemented |
| `prompt.delete_char` | delete the character after the caret | удалить символ после курсора | prompt | — | implemented |
| `prompt.delete_word` | delete the word before the caret | удалить слово перед курсором | prompt | — | implemented |
| `prompt.clear_line` | clear the prompt line | очистить строку ввода | prompt | — | implemented |

### Find

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `find.history_list` | show the find history | показать историю поиска | all contexts | — | implemented |

### Profiles

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `profiles.save_global` | move this application's changes to the global settings | перенести изменения этого приложения в общие настройки | all contexts | — | implemented |
| `profiles.cycle` | choose the profile for this application | выбрать профиль для этого приложения | all contexts | — | implemented |
| `profiles.toggle_enabled` | turn the current profile on or off | включить или выключить текущий профиль | all contexts | — | implemented |
| `profiles.edit_target_cycle` | choose where changes are saved: application, site or global | выбрать, куда сохраняются изменения: приложение, сайт или общие настройки | all contexts | — | implemented |
| `profiles.announce` | report the active profile and where changes are saved | сообщить действующий профиль и куда идут изменения | all contexts | — | implemented |
| `profiles.suspend` | turn profiles off or on | выключить или включить профили | all contexts | — | implemented |

### Mouse emulation

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `mouse.left_click` | click the left mouse button at the mouse position | щёлкнуть левой кнопкой мыши в позиции указателя | all contexts | pointer helper | implemented |
| `mouse.right_click` | click the right mouse button at the mouse position | щёлкнуть правой кнопкой мыши в позиции указателя | all contexts | pointer helper | implemented |
| `mouse.middle_click` | click the middle mouse button at the mouse position | щёлкнуть средней кнопкой мыши в позиции указателя | all contexts | pointer helper | implemented |
| `mouse.left_click_item` | click the review item with the left button | щёлкнуть левой кнопкой по элементу просмотра | all contexts | pointer helper | implemented |
| `mouse.right_click_item` | click the review item with the right button | щёлкнуть правой кнопкой по элементу просмотра | all contexts | pointer helper | implemented |
| `mouse.left_lock_toggle` | lock or unlock the left mouse button | зажать или отпустить левую кнопку мыши | all contexts | pointer helper | implemented |
| `mouse.right_lock_toggle` | lock or unlock the right mouse button | зажать или отпустить правую кнопку мыши | all contexts | pointer helper | implemented |
| `mouse.route_to_review` | move the mouse to the review position | переместить мышь в позицию просмотра | all contexts | pointer helper | implemented |
| `mouse.review_to_pointer` | move the review cursor to the mouse | переместить курсор просмотра к мыши | all contexts | pointer helper | implemented |
| `mouse.say_position` | say the mouse position | сообщить позицию мыши | all contexts | pointer helper | implemented |

### Virtual actions

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `vactions.menu` | show the actions of the current object | показать действия текущего объекта | all contexts | — | implemented |
| `vactions.primary` | run the primary virtual action of the current object | выполнить основное виртуальное действие текущего объекта | all contexts | — | implemented |

### Session, safe mode and diagnostics

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `session.save_diagnostics` | save a diagnostics bundle | сохранить пакет диагностики | all contexts | — | implemented |
| `session.safe_mode_off` | leave safe mode and restart | выйти из безопасного режима и перезапуститься | all contexts | — | implemented |

### Braille

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `braille.pan_left` | pan the braille display one page left | прокрутить брайлевский дисплей на страницу влево | all contexts | — | implemented |
| `braille.pan_right` | pan the braille display one page right | прокрутить брайлевский дисплей на страницу вправо | all contexts | — | implemented |
| `braille.pan_left_half` | pan the braille display half a page left | прокрутить брайлевский дисплей на полстраницы влево | all contexts | — | implemented |
| `braille.pan_right_half` | pan the braille display half a page right | прокрутить брайлевский дисплей на полстраницы вправо | all contexts | — | implemented |
| `braille.pan_left_cell` | pan the braille display one cell left | прокрутить брайлевский дисплей на одну ячейку влево | all contexts | — | implemented |
| `braille.pan_right_cell` | pan the braille display one cell right | прокрутить брайлевский дисплей на одну ячейку вправо | all contexts | — | implemented |
| `braille.refresh` | refresh and reconnect the braille display | обновить и переподключить брайлевский дисплей | all contexts | — | implemented |

### Input and command help

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `input.learn_mode_toggle` | turn learn mode on or off | включить или выключить режим обучения | all contexts | — | implemented |
| `input.pass_next_key` | send the next key to the application | передать следующую клавишу приложению | all contexts | — | implemented |
| `input.sleep_toggle` | turn sleep mode on or off for this application | включить или выключить режим сна для этого приложения | all contexts | — | implemented |
| `input.profile_toggle` | pin focus mode or turn add-on keys off for this site or application | закрепить режим фокуса или выключить клавиши дополнения для этого сайта или приложения | all contexts | — | implemented |
| `input.command_list` | show the list of commands | показать список команд | all contexts | — | implemented |

### Settings and configuration

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `settings.reload` | reload the settings file and discard unsaved changes | перечитать файл настроек и отбросить несохранённые изменения | all contexts | — | implemented |
| `settings.save` | save the current settings | сохранить текущие настройки | all contexts | — | implemented |
| `settings.open` | open the settings window | открыть окно настроек | all contexts | — | implemented |
| `settings.report_problems` | report problems found in the settings file | сообщить о проблемах в файле настроек | all contexts | — | implemented |

### Debug and explain

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `debug.node_info` | report debug information about the focused object | сообщить отладочные сведения о текущем объекте | all contexts | — | implemented |
| `debug.app_info` | report debug information about the application | сообщить отладочные сведения о приложении | all contexts | — | implemented |
| `debug.explain_last` | explain where the words of the last utterance came from | объяснить, откуда взялись слова последней фразы | all contexts | — | planned |

### Application

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `gorca.quit` | quit the screen reader | выйти из программы экранного доступа | all contexts | — | implemented |

### Notifications

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `notifications.list` | show recent notifications | показать последние уведомления | all contexts | — | implemented |

### Experience layer

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `experience.reset` | reset local experience data | сбросить локальные данные опыта | all contexts | — | implemented |

### Map mode

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `map.open` | open the map of the current scope | открыть карту текущей области | focus, browse, review, map | — | implemented |
| `map.move_up` | move one non-empty map cell up | перейти на одну непустую ячейку карты вверх | map | — | implemented |
| `map.move_down` | move one non-empty map cell down | перейти на одну непустую ячейку карты вниз | map | — | implemented |
| `map.move_left` | move one non-empty map cell left | перейти на одну непустую ячейку карты влево | map | — | implemented |
| `map.move_right` | move one non-empty map cell right | перейти на одну непустую ячейку карты вправо | map | — | implemented |
| `map.zoom_in` | zoom into the current map cell or open its members | приблизить текущую ячейку карты или открыть её элементы | map | — | implemented |
| `map.zoom_out` | zoom out one map level or leave the map | отдалиться на один уровень карты или закрыть карту | map | — | implemented |
| `map.members_next` | move to the next member of the current map cell | перейти к следующему элементу текущей ячейки карты | map | — | implemented |
| `map.members_prev` | move to the previous member of the current map cell | перейти к предыдущему элементу текущей ячейки карты | map | — | implemented |
| `map.activate` | activate the current map member and leave the map | активировать текущий элемент карты и закрыть карту | map | — | implemented |
| `map.where` | report the current map cell position, path, label and count | сообщить позицию, путь, метку и число элементов текущей ячейки карты | map | — | implemented |
| `map.lens` | cycle the map lens | переключить линзу карты | map | — | implemented |
| `map.focus` | move the map cursor to the focused item's cell | перейти к ячейке карты с текущим фокусом | map | — | implemented |
| `map.exit` | leave the map | закрыть карту | map | — | implemented |
| `map.source` | choose content or experience map as the map source | выбрать источник карты: содержимое или опыт | focus, browse, review, map | — | implemented |

The presets bind the map-mode defaults in `[keymap.map]`: arrows to `map.move_*`, Return/KP_Enter
to `map.zoom_in` (which activates the current member once in Members), Space to `map.activate`,
Escape/Backspace to `map.zoom_out` (which exits at the top level), Tab/Shift+Tab to
`map.members_next/prev`, L/W/F to `map.lens/where/focus`, and `q` or `gorca+alt+shift+m` to
`map.exit`. `map.open` and `map.source` are bound in focus, browse and review on
`gorca+alt+shift+m` and `gorca+alt+shift+s`. Override or unbind any chord in `[keymap.<context>]`
or with `gorca ctl commands bind`; pick a context the command allows.

## Key map presets and binding commands

Shipped presets are selected by `[keyboard] preset = "nvda"` (default) or `"orca"` and `[keyboard] layout = "desktop"` (default) or `"laptop"`. The gorca modifier defaults to `Insert`, `KP_Insert` and `Caps_Lock` (`[keyboard] modifiers`); the preset files live in `crates/gorca-config/presets/`. Braille display keys use `brl+<key>` chords from `crates/gorca-config/presets/braille.toml` in the same tables. User overrides in `[keymap.<context>]` layer over the preset; `[keymap] replace_preset = true` uses only your tables. See [`docs/config-reference.md`](../config-reference.md#live-settings-keymaps-and-content-edits), [`docs/user-guide/getting-started.md`](getting-started.md) and [`docs/user-guide/braille.md`](braille.md).

Binding examples:

```sh
gorca ctl commands list                    # effective chords and overrides
gorca ctl commands bind focus "gorca+alt+shift+n" notifications.list
gorca ctl commands bind browse "gorca+alt+shift+b" browse.gist
gorca ctl commands bind browse "gorca+alt+shift+m" map.open
gorca ctl commands bind focus "gorca+alt+shift+s" map.source
gorca ctl commands bind map "j" map.move_down     # Map-context defaults are in [keymap.map]
```

Preview commands validate their context and runtime gate: a preview command with `experimental.representation` off answers "preview disabled"; `browse.related` needs `representation` + `related`; `browse.gist` needs `representation` + `related` + `summaries`; `map.open`, `browse.map` and content map navigation need `representation` + `semantic_graph` + `map_surface`; `browse.experience_map` and the experience map source need `experience` + `experience_map` (with `experience_model` when the learned model is to be used).

### Onboarding

| Command | English | Русский | Contexts | Requires | State |
|---|---|---|---|---|---|
| `onboarding.start` | start or restart the first-run tutorial | запустить или перезапустить первое обучение | all contexts | — | implemented |
| `onboarding.reset` | reset onboarding to not started | сбросить обучение в начальное состояние | all contexts | — | implemented |
| `onboarding.status` | report the onboarding state | сообщить состояние обучения | all contexts | — | implemented |

The in-reader commands are unavailable in safe mode (they announce that onboarding is not
available). `onboarding.start` restarts the chooser at Language in the running daemon;
`onboarding.reset` clears the persisted choices and returns to `not_started`; `onboarding.status`
speaks the current state name (`not_started`, `language`, `keyboard`, `speech`, `practice`,
`done` or `skipped`).

## Related documents

- [Getting started: first run, takeover and key map basics](getting-started.md)
- [Installing gorca: Debian packages, apt repository and portable bundle](install.md)
- [Configuration reference](../config-reference.md)
- [Adaptive layers, experience, maps and weights](adaptive-layers.md)
- [Representation preview](representation.md) and [content backend](content-backend.md)
- [Braille output](braille.md)
- [Source and format guide](../guide/writing-a-plugin.md)

