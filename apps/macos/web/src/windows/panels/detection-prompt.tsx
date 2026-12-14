import { XIcon } from "lucide-react";
import { useRef } from "react";
import appIcon from "@/assets/app-icon.png";
import { focusRingClass } from "@/components/ui";
import { cn } from "@/lib/cn";
import { PanelBar, softButtonClass } from "./panel-bar";
import {
	type PanelAction,
	type PanelShell,
	panelShell,
	useReportSize,
} from "./panel-shell";

/**
 * The detection prompt
 * (`#/panel/prompt?app=<name>&seconds=<n>&raised=<n>`), laid out as
 * Jamie's, at Jamie's size (about 416 by 72): "<App> opened the
 * microphone" and one short line under it, a soft Record button carrying
 * the app icon, and a small round X on the pill's top-right corner. No countdown on
 * screen: nothing is at stake when the prompt closes, and the host times
 * it out. The shell opens the panel with the request in the
 * route and hides it when the host clears the prompt. Both buttons tell
 * the shell which prompt they were: the X dismisses it, Record has the
 * host's detection controller record the call, attributed to the app the
 * prompt named, which `recording.start` could not carry.
 */

export interface PromptRequest {
	appName: string;
	seconds: number;
	/**
	 * The shell's number for this prompt (`raised`), sent back with the X
	 * so a click that lands while the next prompt loads dismisses only the
	 * prompt it was aimed at.
	 */
	raised?: number;
}

/** The request from the route's query; a missing name is "An app". */
export function parsePromptRequest(params: URLSearchParams): PromptRequest {
	const seconds = Number(params.get("seconds"));
	const raised = Number(params.get("raised"));
	return {
		appName: params.get("app")?.trim() || "An app",
		seconds: Number.isFinite(seconds) && seconds > 0 ? seconds : 60,
		...(Number.isSafeInteger(raised) && raised > 0 ? { raised } : {}),
	};
}

export function DetectionPrompt({
	request,
	shell = panelShell(),
}: {
	request: PromptRequest;
	shell?: PanelShell;
}) {
	const bar = useRef<HTMLDivElement>(null);
	useReportSize(bar, shell);
	const answer = (action: PanelAction) => {
		const params =
			request.raised === undefined ? undefined : { raised: request.raised };
		shell.call(action, params).catch((cause: unknown) => {
			console.error(`panel: ${action} failed`, cause);
		});
	};

	// The wrapper leaves 8 px above and right of the pill for the X, which
	// sits on the pill's corner as Jamie's does; the window is the wrapper's
	// size, so the X is not clipped.
	return (
		<div className="relative inline-flex pt-2 pr-2" ref={bar}>
			<PanelBar
				className="h-18 min-w-[416px] max-w-[520px] gap-4 pr-3 pl-5"
				data-testid="detection-prompt"
			>
				<div className="flex min-w-0 flex-col gap-0.5">
					<p
						className="truncate font-medium text-foreground text-reading"
						data-testid="prompt-title"
					>
						{request.appName} opened the microphone
					</p>
					<p className="truncate text-label text-muted-foreground">
						Audio stays on this device.
					</p>
				</div>
				<button
					aria-label="Record with Steno"
					className={cn(
						softButtonClass,
						"ml-auto h-11 gap-2 pr-3.5 pl-2 font-semibold text-reading",
					)}
					data-testid="prompt-record"
					onClick={() => answer("recordFromPrompt")}
					type="button"
				>
					<img
						alt=""
						className="size-6 rounded-md"
						draggable={false}
						height={24}
						src={appIcon}
						width={24}
					/>
					Record
				</button>
			</PanelBar>
			<button
				aria-label="Not now"
				className={cn(
					"absolute top-0 right-0 inline-flex size-5 items-center justify-center rounded-full border border-border bg-popover text-muted-foreground transition-colors duration-(--duration-functional) ease-standard hover:text-foreground [&_svg]:size-3",
					focusRingClass,
				)}
				data-testid="prompt-dismiss"
				onClick={() => answer("dismissPrompt")}
				title="Not now"
				type="button"
			>
				<XIcon strokeWidth={2.5} />
			</button>
		</div>
	);
}
