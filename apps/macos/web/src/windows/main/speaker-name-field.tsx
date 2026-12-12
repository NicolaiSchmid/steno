import {
	type LucideIcon,
	PlusIcon,
	UndoIcon,
	UserXIcon,
	XIcon,
} from "lucide-react";
import {
	type ChangeEvent,
	type FocusEvent,
	type KeyboardEvent,
	type ReactNode,
	useEffect,
	useId,
	useRef,
	useState,
} from "react";
import type { BridgeClient } from "@/bridge/client";
import type { SpeakerOption } from "@/bridge/contract";
import { useBridge } from "@/bridge/hooks";
import { BridgeError } from "@/bridge/transport";
import {
	Avatar,
	activeInsetClass,
	Button,
	Input,
	ResultLine,
} from "@/components/ui";
import { menuItemVariants } from "@/components/ui/menu";
import { cn } from "@/lib/cn";
import {
	groupOptions,
	isDismissed,
	isMe,
	isNamed,
	isSuggested,
	meetingPeopleOptions,
	NOT_A_PERSON,
	type OptionRow,
	optionText,
	type PickScope,
	type Speaker,
	voiceLabel,
} from "./speaker-names";

const SPEAKER_QUERY_DEBOUNCE_MS = 150;

/**
 * How a pick ended: the host took it, took it by combining the voice into
 * the person's other voice of the meeting, or it failed with the host's
 * message.
 */
export type SelectOutcome =
	| { kind: "committed" }
	| { kind: "combined" }
	| { kind: "failed"; message: string };

/**
 * Sends a pick as `speakers.select` without `combine`. When the host
 * refuses it as `wouldCombine` (the person already owns another voice of
 * the meeting, so naming would merge the two), the pick goes again with
 * `combine: true`: combining is undoable (`speakers.separate`), so it asks
 * nothing first, and the caller offers Undo. Whether a pick combines is the
 * host's call, so a Create or a Suggested pick that resolves to an owner
 * combines too. A voice match changed to someone else is a No to the match
 * first (`speakers.reject`), so that person is not suggested for the voice
 * again; picking the matched person confirms it. Never rejects: any
 * failure comes back as `failed`.
 */
export async function selectSpeaker(
	client: BridgeClient,
	speaker: Speaker,
	option: SpeakerOption,
): Promise<SelectOutcome> {
	const params = { speakerID: speaker.id, option };
	try {
		if (
			isSuggested(speaker) &&
			speaker.personID &&
			option.personID !== speaker.personID
		) {
			await client.call("speakers.reject", {
				speakerID: speaker.id,
				personID: speaker.personID,
			});
		}
		try {
			await client.call("speakers.select", { ...params, combine: false });
			return { kind: "committed" };
		} catch (cause) {
			if (!(cause instanceof BridgeError) || cause.code !== "wouldCombine") {
				throw cause;
			}
		}
		await client.call("speakers.select", { ...params, combine: true });
		return { kind: "combined" };
	} catch (cause) {
		console.error("bridge: speakers.select failed", cause);
		return {
			kind: "failed",
			message: cause instanceof Error ? cause.message : String(cause),
		};
	}
}

/**
 * A failed pick where it happened: the host's message in red, announced,
 * with Retry, which sends the same pick again; without `onRetry` (a refusal
 * that trying again cannot change) the line has no Retry.
 */
export function SelectFailure({
	message,
	onRetry,
	testID,
	className,
}: {
	message: string;
	onRetry?: (() => void) | undefined;
	testID?: string;
	className?: string;
}) {
	return (
		<ResultLine
			actions={
				onRetry ? (
					<Button
						data-testid={testID ? `${testID}-retry` : undefined}
						onClick={onRetry}
						size="xs"
						variant="outline"
					>
						Retry
					</Button>
				) : undefined
			}
			className={className}
			data-testid={testID}
			tone="destructive"
		>
			{message}
		</ResultLine>
	);
}

/**
 * What a voice offers besides a name, under its options while nothing is
 * typed: Not a person for an unnamed voice (never Me), Remove name for a
 * named one (for a voice match, a No to it), Restore for one that is not a
 * person.
 */
export type FieldAction = "dismiss" | "clear" | "restore";

const ACTIONS: Record<FieldAction, { label: string; icon: LucideIcon }> = {
	dismiss: { label: NOT_A_PERSON, icon: UserXIcon },
	clear: { label: "Remove name", icon: XIcon },
	restore: { label: "Restore", icon: UndoIcon },
};

/** The action a voice offers in its field, if any (`FieldAction`). */
export function fieldAction(speaker: Speaker): FieldAction | undefined {
	if (isDismissed(speaker)) {
		return "restore";
	}
	if (isNamed(speaker)) {
		return "clear";
	}
	return isMe(speaker) ? undefined : "dismiss";
}

/**
 * A typed search asked on another voice's behalf (a turn without a voice):
 * that voice's own evidence ("Sounds like", "Last invitee left") says
 * nothing about this paragraph, so it goes; a name heard in the meeting or
 * an invitee stays. Typed, the hosts leave none of that voice's Noes out.
 */
function withoutVoiceReasons(
	options: readonly SpeakerOption[],
): SpeakerOption[] {
	return options.map((option) => {
		if (option.reason !== "voice" && option.reason !== "lastInvitee") {
			return option;
		}
		const { reason: _reason, strength: _strength, ...rest } = option;
		return rest;
	});
}

interface ActionRow {
	action: FieldAction;
}

type Entry = OptionRow | ActionRow;

function isAction(entry: Entry | undefined): entry is ActionRow {
	return entry !== undefined && "action" in entry;
}

export interface SpeakerNameFieldProps {
	/** The voice named; none for a transcript turn without a voice. */
	speaker: Speaker | undefined;
	/**
	 * When `speaker` is none, nothing typed lists the people named in this
	 * meeting (`meetingPeopleOptions`), and a typed name searches the people
	 * through this other voice of the meeting, its voice-only reasons left
	 * out; without one, a typed name can only be created.
	 */
	optionsSpeakerID?: string | undefined;
	/**
	 * The meeting's invitees nobody's voice is yet (the snapshot's
	 * `invitees`): what a turn without a voice suggests before anything is
	 * typed.
	 */
	invitees?: readonly SpeakerOption[] | undefined;
	/** A transcript pick for one paragraph names no voice (`groupOptions`). */
	scope?: PickScope;
	/** Every speaker of the meeting, for "Also speaking here". */
	speakers: readonly Speaker[];
	/** Called with the highlighted option and the typed text on Enter or a click. */
	onSubmit: (option: SpeakerOption, text: string) => void;
	/** Escape. */
	onCancel: () => void;
	/**
	 * Focus left the field and its scope (the edit ends without a pick),
	 * for `to`, or for nothing (a click on the panel's background).
	 */
	onLeave?: (to: Element | null) => void;
	/** Tab or Shift+Tab: the edit ends and focus moves to a neighbouring row. */
	onTab?: (backward: boolean) => void;
	/**
	 * The voice's action row (`fieldAction`) was chosen; without a handler
	 * the field offers none.
	 */
	onAction?: (action: FieldAction) => void;
	/** The text to reopen with after a failed or cancelled pick. */
	initialText?: string;
	/** Under the field, above the options: a failed pick's line with Retry. */
	notice?: ReactNode;
	/** The options list's height cap; the panel keeps the evidence above it. */
	listClassName?: string;
	className?: string;
}

type Answer =
	| { query: string; kind: "options"; options: readonly SpeakerOption[] }
	| { query: string; kind: "failed" };

/**
 * The text field that names one voice, with the host's options under it
 * (`groupOptions`), asked for as the text changes (`speakers.options`,
 * debounced). Up and Down move the highlight, and only they draw its
 * focus line: the first row is highlighted (and announced) from the start
 * so Enter takes it, without the line. Home and End stay with the caret.
 * Enter acts only on the highlighted row, and only once the options
 * are for the text on screen: while they load the list says "Searching…"
 * and Enter does nothing, so nothing is chosen that was not seen. If they
 * fail to load the list says so and keeps a highlighted Create row for the
 * typed name. Escape gives up and Tab moves on (`onTab`); an input
 * method's composing Enter is left alone. Focus leaving the field ends the
 * edit (`onLeave`), unless it stays inside the nearest `data-naming-scope`
 * (the row's evidence). The placeholder is the voice's label, a question
 * for a paragraph without a voice (`NO_VOICE_PLACEHOLDER`); nothing is
 * prefilled. While nothing is typed the voice's action (Not a person,
 * Remove name, Restore) closes the list; it is highlighted only by the
 * arrows or the pointer, never by the list arriving, so Enter cannot
 * dismiss or unname a voice unseen.
 */
/**
 * The empty field's placeholder for a paragraph without a voice: a
 * question, so it never reads as a name already given.
 */
export const NO_VOICE_PLACEHOLDER = "Who said this?";

export function SpeakerNameField({
	speaker,
	optionsSpeakerID,
	invitees,
	scope = "voice",
	speakers,
	onSubmit,
	onCancel,
	onLeave,
	onTab,
	onAction,
	initialText = "",
	notice,
	listClassName,
	className,
}: SpeakerNameFieldProps) {
	const client = useBridge();
	const id = useId();
	const [query, setQuery] = useState(initialText);
	const [answer, setAnswer] = useState<Answer | null>(null);
	const [active, setActive] = useState(0);
	// Whether the pointer, not the keys, last moved the highlight; only the
	// arrows draw the inset focus line on it, never the list arriving.
	const [pointing, setPointing] = useState(false);
	// Whether the arrows or the pointer chose the highlight since the list
	// arrived; until then an action row is never highlighted.
	const [moved, setMoved] = useState(false);
	const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
	const request = useRef(0);
	const list = useRef<HTMLDivElement>(null);

	const askID = speaker?.id ?? optionsSpeakerID;

	function load(text: string) {
		const ticket = ++request.current;
		const typed = text.trim();
		if (askID === undefined || (!speaker && !typed)) {
			// No voice of its own: the people named here, nobody's Noes or
			// evidence; with nobody to ask, the typed name can only be created.
			setAnswer({
				query: text,
				kind: "options",
				options: typed
					? [{ kind: "create", label: typed }]
					: meetingPeopleOptions(speakers, invitees),
			});
			setActive(0);
			setMoved(false);
			return;
		}
		client
			.call("speakers.options", { speakerID: askID, query: text })
			.then((reply) => {
				if (ticket === request.current) {
					setAnswer({
						query: text,
						kind: "options",
						options: speaker
							? reply.options
							: withoutVoiceReasons(reply.options),
					});
					setActive(0);
					setMoved(false);
				}
			})
			.catch((cause: unknown) => {
				console.error("bridge: speakers.options failed", cause);
				if (ticket === request.current) {
					setAnswer({ query: text, kind: "failed" });
					setActive(0);
					setMoved(false);
				}
			});
	}

	// biome-ignore lint/correctness/useExhaustiveDependencies: one first request per speaker; `load` reads the latest id through the closure.
	useEffect(() => {
		load(initialText);
		return () => {
			clearTimeout(timer.current);
			request.current += 1;
		};
	}, [askID]);

	const typed = query.trim();
	const loading = answer === null || answer.query !== query;
	const failed = !loading && answer.kind === "failed";
	const groups = loading
		? []
		: answer.kind === "options"
			? groupOptions(answer.options, query, speaker, speakers, scope)
			: typed
				? [
						{
							id: "create" as const,
							label: "New person",
							rows: [{ option: { kind: "create" as const, label: typed } }],
						},
					]
				: [];
	const action =
		speaker && onAction && !loading && !typed
			? fieldAction(speaker)
			: undefined;
	const flat: Entry[] = [
		...groups.flatMap((group) => group.rows),
		...(action ? [{ action }] : []),
	];
	const clamped = Math.min(active, flat.length - 1);
	const highlightedAt = !moved && isAction(flat[clamped]) ? -1 : clamped;
	const highlighted = highlightedAt < 0 ? undefined : flat[highlightedAt];

	function choose(entry: Entry) {
		if (isAction(entry)) {
			onAction?.(entry.action);
		} else {
			onSubmit(entry.option, query);
		}
	}

	// biome-ignore lint/correctness/useExhaustiveDependencies: follows the highlight only.
	useEffect(() => {
		list.current
			?.querySelector("[data-highlighted]")
			?.scrollIntoView?.({ block: "nearest" });
	}, [highlightedAt, answer]);

	function onChange(event: ChangeEvent<HTMLInputElement>) {
		const value = event.target.value;
		setQuery(value);
		clearTimeout(timer.current);
		timer.current = setTimeout(() => load(value), SPEAKER_QUERY_DEBOUNCE_MS);
	}

	function onKeyDown(event: KeyboardEvent<HTMLInputElement>) {
		// WebKit sends the Enter that ends a composition as keyCode 229.
		if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) {
			return;
		}
		if (event.key === "ArrowDown" || event.key === "ArrowUp") {
			event.preventDefault();
			if (flat.length > 0) {
				const step = event.key === "ArrowDown" ? 1 : -1;
				setActive(Math.min(Math.max(highlightedAt + step, 0), flat.length - 1));
				setPointing(false);
				setMoved(true);
			}
		} else if (event.key === "Enter") {
			event.preventDefault();
			if (!loading && highlighted) {
				choose(highlighted);
			}
		} else if (event.key === "Escape") {
			// The field gives up; the popover around it stays open.
			event.preventDefault();
			event.stopPropagation();
			event.nativeEvent.stopImmediatePropagation();
			onCancel();
		} else if (event.key === "Tab" && onTab) {
			// Moving on is not a pick: the row below takes focus, the text goes.
			event.preventDefault();
			onTab(event.shiftKey);
		}
	}

	function onBlur(event: FocusEvent<HTMLDivElement>) {
		// Focus may go to the evidence around the field (the row's play
		// button) without ending the edit: `data-naming-scope` marks it.
		const scope =
			event.currentTarget.closest("[data-naming-scope]") ?? event.currentTarget;
		// Another app taking focus is no leaving: the field is there on return.
		if (
			onLeave &&
			document.hasFocus() &&
			!scope.contains(event.relatedTarget)
		) {
			onLeave(
				event.relatedTarget instanceof Element ? event.relatedTarget : null,
			);
		}
	}

	const listID = `${id}-options`;
	const optionID = (index: number) => `${id}-option-${index}`;

	return (
		// biome-ignore lint/a11y/noStaticElementInteractions: focus leaving the field and its options, together, ends editing.
		<div className={className} onBlur={onBlur}>
			<Input
				aria-activedescendant={
					highlighted && !loading ? optionID(highlightedAt) : undefined
				}
				aria-autocomplete="list"
				aria-busy={loading}
				aria-controls={listID}
				aria-expanded={flat.length > 0}
				aria-label={
					speaker && scope === "voice"
						? `Name for ${speaker.clusterLabel}`
						: "Name for this paragraph"
				}
				autoFocus
				data-testid={`speaker-field-${speaker?.id ?? "turn"}`}
				onChange={onChange}
				onKeyDown={onKeyDown}
				placeholder={
					!speaker
						? NO_VOICE_PLACEHOLDER
						: isNamed(speaker)
							? speaker.displayName
							: isMe(speaker)
								? "Your name"
								: voiceLabel(speaker)
				}
				role="combobox"
				size="sm"
				value={query}
			/>
			{notice ? (
				// WebKit focuses no button on click; without this the field
				// would lose focus to the popup and close before Retry ran.
				// biome-ignore lint/a11y/noStaticElementInteractions: keeps focus in the field; the buttons inside take the click.
				<div onMouseDown={(event) => event.preventDefault()}>{notice}</div>
			) : null}
			{loading ? (
				<p
					className="m-0 mt-1.5 px-2 py-1 text-body text-muted-foreground"
					data-testid="speaker-options-searching"
				>
					Searching…
				</p>
			) : failed ? (
				<ResultLine
					className="mt-1.5"
					data-testid="speaker-options-failed"
					tone="destructive"
				>
					People could not be loaded
				</ResultLine>
			) : null}
			<div
				aria-label="People"
				className={cn(
					"mt-1.5 flex flex-col gap-0.5 overflow-y-auto empty:hidden",
					listClassName ?? "max-h-64",
				)}
				data-keys={moved && !pointing ? "" : undefined}
				id={listID}
				// Clicks in the list keep focus in the field, so the edit goes on.
				onMouseDown={(event) => event.preventDefault()}
				onMouseMove={() => setPointing(true)}
				ref={list}
				role="listbox"
			>
				{groups.map((group) => (
					// biome-ignore lint/a11y/useSemanticElements: a listbox groups its options with role="group"; a fieldset is for form controls.
					<div
						aria-label={group.label}
						className="flex flex-col gap-0.5"
						key={group.id}
						role="group"
					>
						{group.id !== "create" ? (
							<div
								aria-hidden="true"
								className="px-2 pt-1.5 pb-0.5 text-caption text-muted-foreground"
							>
								{group.label}
							</div>
						) : null}
						{group.rows.map((row) => {
							const at = flat.indexOf(row);
							const isActive = row === highlighted;
							const { option } = row;
							return (
								// biome-ignore lint/a11y/useKeyWithClickEvents: focus stays in the combobox, which owns the keys (aria-activedescendant).
								<div
									aria-selected={isActive}
									className={cn(menuItemVariants(), activeInsetClass)}
									data-highlighted={isActive ? "" : undefined}
									id={optionID(at)}
									key={`${option.kind}-${option.personID ?? option.label}`}
									onClick={() => choose(row)}
									onMouseMove={() => {
										setActive(at);
										setMoved(true);
									}}
									role="option"
									tabIndex={-1}
								>
									{option.kind === "person" ? (
										<Avatar
											aria-hidden="true"
											{...(row.colorIndex === undefined
												? {}
												: { index: row.colorIndex })}
											name={option.label}
											size="sm"
										/>
									) : (
										<PlusIcon aria-hidden="true" />
									)}
									<span className="min-w-0 flex-1 truncate">
										{optionText(option)}
										{row.combines ? (
											<span className="text-muted-foreground">
												{" · "}
												{row.combines}
											</span>
										) : null}
									</span>
									{row.reason ? (
										<span className="shrink-0 text-meta text-muted-foreground">
											{row.reason}
										</span>
									) : null}
								</div>
							);
						})}
					</div>
				))}
				{action ? (
					<ActionOption
						action={action}
						highlighted={highlighted !== undefined && isAction(highlighted)}
						id={optionID(flat.length - 1)}
						onChoose={() => onAction?.(action)}
						onPoint={() => {
							setActive(flat.length - 1);
							setMoved(true);
						}}
					/>
				) : null}
			</div>
		</div>
	);
}

/**
 * The voice's action at the end of the list, under a rule: an option like
 * the others, so the arrows and Enter reach it.
 */
function ActionOption({
	action,
	highlighted,
	id,
	onChoose,
	onPoint,
}: {
	action: FieldAction;
	highlighted: boolean;
	id: string;
	onChoose: () => void;
	onPoint: () => void;
}) {
	const { label, icon: Icon } = ACTIONS[action];
	return (
		<div className="mt-1 border-border border-t pt-1">
			{/* biome-ignore lint/a11y/useKeyWithClickEvents: focus stays in the combobox, which owns the keys (aria-activedescendant). */}
			<div
				aria-selected={highlighted}
				className={cn(menuItemVariants(), activeInsetClass)}
				data-highlighted={highlighted ? "" : undefined}
				data-testid={`speaker-action-${action}`}
				id={id}
				onClick={onChoose}
				onMouseMove={onPoint}
				role="option"
				tabIndex={-1}
			>
				<Icon aria-hidden="true" />
				<span className="min-w-0 flex-1 truncate">{label}</span>
			</div>
		</div>
	);
}
