import {
	CircleAlertIcon,
	CloudIcon,
	CloudUploadIcon,
	InfoIcon,
	TriangleAlertIcon,
	UserRoundIcon,
} from "lucide-react";
import type { JuneSettingsSnapshot } from "@/bridge/contract";
import { send, useBridge } from "@/bridge/hooks";
import {
	Button,
	Callout,
	Disclosure,
	FormCard,
	FormRow,
	FormValue,
	Switch,
} from "@/components/ui";
import { usePlatform } from "@/lib/platform";

type SignInMethod = "google" | "microsoft" | "email";

/**
 * What June receives in June mode, the one sentence the README and the
 * site say too.
 */
export const JUNE_RECEIVES =
	"June receives the transcript, summary, speaker names and suggestions, and the voice profiles you consented to. Never audio.";

/** What "Sync with June now" sends, asked once after signing in. */
export const SYNC_QUESTION =
	"Steno sends every meeting on this computer to June, then each new one as it finishes. Never audio.";

/** "Sending 12 meetings to June…" while a sync counts down, else null. */
export function sendingLine(left: number): string | null {
	if (left <= 0) {
		return null;
	}
	return left === 1
		? "Sending 1 meeting to June…"
		: `Sending ${left} meetings to June…`;
}

/** "Last synced 12:50" in the viewer's time, or null before the first sync. */
export function lastSyncedLine(at: string | undefined): string | null {
	if (!at) {
		return null;
	}
	const date = new Date(at);
	if (Number.isNaN(date.getTime())) {
		return null;
	}
	return `Last synced ${date.toLocaleString(undefined, {
		dateStyle: "medium",
		timeStyle: "short",
	})}`;
}

function SignInButtons({ disabled }: { disabled: boolean }) {
	const client = useBridge();
	const signIn = (method: SignInMethod) =>
		send(client, "settings.june.signIn", { method });
	return (
		<div className="flex flex-wrap gap-2">
			<Button
				data-testid="june-sign-in-google"
				disabled={disabled}
				onClick={() => signIn("google")}
				size="sm"
				variant="primary"
			>
				Sign in with Google
			</Button>
			<Button
				data-testid="june-sign-in-microsoft"
				disabled={disabled}
				onClick={() => signIn("microsoft")}
				size="sm"
				variant="outline"
			>
				Sign in with Microsoft
			</Button>
			<Button
				data-testid="june-sign-in-email"
				disabled={disabled}
				onClick={() => signIn("email")}
				size="sm"
				variant="outline"
			>
				Sign in with email
			</Button>
		</div>
	);
}

/** A sign-in or sign-out that did not finish, with the original text folded away. */
function OperationError({ june }: { june: JuneSettingsSnapshot }) {
	if (!june.error) {
		return null;
	}
	return (
		<div className="flex flex-col gap-1.5 px-3 pb-3" data-testid="june-error">
			<Callout
				icon={<CircleAlertIcon aria-hidden="true" />}
				title={june.error}
				variant="destructive"
			/>
			{june.errorDetails ? (
				<Disclosure data-testid="june-error-details">
					{june.errorDetails}
				</Disclosure>
			) : null}
		</div>
	);
}

/**
 * June mode's account card, beside local mode: signed out it offers
 * "Sign in with June" and says what June would receive; signed in it shows
 * the account and Sign out, then asks whether to sync with June now
 * (signing in sends nothing); syncing it shows the sync's state and Stop
 * syncing. Shown only where the host publishes `settings.june`.
 */
export function JuneAccountCard({ june }: { june: JuneSettingsSnapshot }) {
	const client = useBridge();
	const { words } = usePlatform();
	const localLine = `Local mode: every meeting stays on this ${words.computer}, and audio never leaves it.`;

	if (!june.signedIn) {
		return (
			<FormCard
				data-testid="june-card"
				footer={`${localLine} ${JUNE_RECEIVES}`}
				title="June"
			>
				<FormRow
					description="Send finished meetings to your June account and keep them in step there."
					label="Sign in with June"
				/>
				<OperationError june={june} />
				{june.signingIn ? (
					<Callout
						actions={
							<Button
								data-testid="june-cancel-sign-in"
								onClick={() => send(client, "settings.june.cancelSignIn")}
								size="sm"
								variant="outline"
							>
								Cancel
							</Button>
						}
						data-testid="june-signing-in"
						icon={<InfoIcon aria-hidden="true" />}
						title="Finish signing in in your browser."
						variant="info"
					/>
				) : (
					<div className="px-3 pb-3">
						<SignInButtons disabled={false} />
					</div>
				)}
			</FormCard>
		);
	}

	const account = june.account?.email ?? june.account?.name ?? "June account";
	const accountRow = (
		<FormRow
			control={
				<>
					<FormValue
						data-testid="june-account"
						icon={<UserRoundIcon aria-hidden="true" />}
					>
						{account}
					</FormValue>
					<Button
						data-testid="june-sign-out"
						onClick={() => send(client, "settings.june.signOut")}
						size="sm"
						variant="outline"
					>
						Sign out
					</Button>
				</>
			}
			description={june.syncing ? undefined : "Not syncing with June yet."}
			label="Signed in"
		/>
	);

	if (!june.syncing) {
		return (
			<FormCard data-testid="june-card" footer={JUNE_RECEIVES} title="June">
				{accountRow}
				<OperationError june={june} />
				<Callout
					actions={
						<Button
							data-testid="june-start-sync"
							onClick={() => send(client, "settings.june.startSync")}
							size="sm"
							variant="primary"
						>
							Sync with June now
						</Button>
					}
					data-testid="june-sync-question"
					description={SYNC_QUESTION}
					icon={<CloudUploadIcon aria-hidden="true" />}
					title="Sync your meetings with June?"
					variant="info"
				/>
			</FormCard>
		);
	}

	const progress =
		sendingLine(june.meetingsToSync) ??
		lastSyncedLine(june.lastSyncedAt) ??
		"Not synced yet.";
	return (
		<FormCard data-testid="june-card" footer={JUNE_RECEIVES} title="June">
			{accountRow}
			<FormRow
				control={
					<Button
						data-testid="june-stop-sync"
						onClick={() => send(client, "settings.june.stopSync")}
						size="sm"
						variant="outline"
					>
						Stop syncing
					</Button>
				}
				description={<span data-testid="june-sync-progress">{progress}</span>}
				label="Syncing every meeting"
			/>
			<OperationError june={june} />
			{june.needsSignIn ? (
				<Callout
					data-testid="june-needs-sign-in"
					description="Meetings wait on this computer until you sign in again."
					icon={<TriangleAlertIcon aria-hidden="true" />}
					title="June no longer accepts this sign-in."
					variant="warning"
				/>
			) : june.syncError ? (
				<Callout
					data-testid="june-sync-error"
					description="Steno tries again on its own."
					icon={<CircleAlertIcon aria-hidden="true" />}
					title={june.syncError}
					variant="warning"
				/>
			) : null}
			{june.needsSignIn ? (
				<div className="px-3 pb-3">
					<SignInButtons disabled={june.signingIn} />
				</div>
			) : null}
		</FormCard>
	);
}

/**
 * The consent question per voice profile: a profile goes to June only
 * once the user confirms the statement (their own voice, or the person
 * agreed); turning it off deletes it in June and keeps it here.
 */
export function JuneVoiceProfilesCard({
	june,
}: {
	june: JuneSettingsSnapshot;
}) {
	const client = useBridge();
	if (!june.signedIn || !june.syncing || june.profiles.length === 0) {
		return null;
	}
	return (
		<FormCard
			data-testid="june-voices"
			footer={`Voice profiles without your confirmation stay on this computer. Statement version ${june.statements.version}.`}
			title="Voice profiles in June"
		>
			{june.profiles.map((profile) => {
				const statement = profile.isMe
					? june.statements.own
					: june.statements.confirmed;
				return (
					<FormRow
						control={
							<Switch
								aria-label={`${profile.name}: ${statement}`}
								checked={profile.consent !== undefined}
								data-testid={`june-consent-${profile.personID}`}
								onCheckedChange={(value) =>
									send(client, "settings.june.setConsent", {
										personID: profile.personID,
										...(value
											? { consent: profile.isMe ? "self" : "confirmed" }
											: {}),
									})
								}
							/>
						}
						description={statement}
						icon={<CloudIcon aria-hidden="true" />}
						key={profile.personID}
						label={profile.isMe ? `${profile.name} (you)` : profile.name}
					/>
				);
			})}
		</FormCard>
	);
}
