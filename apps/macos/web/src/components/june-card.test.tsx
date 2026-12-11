import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { callsTo, createBridgeHarness, renderWithBridge } from "@/test/bridge";
import { ExportSection } from "@/windows/settings/export-section";
import { JUNE_RECEIVES, lastSyncedLine } from "./june-card";

describe("June mode in Settings > Export", () => {
	it("is absent where the host offers no June (the Swift app)", async () => {
		const harness = await createBridgeHarness();
		renderWithBridge(<ExportSection />, harness);
		expect(screen.getByTestId("export-enabled")).toBeInTheDocument();
		expect(screen.queryByTestId("june-card")).not.toBeInTheDocument();
	});

	it("offers the sign-in next to local mode and says what June receives", async () => {
		const user = userEvent.setup();
		const harness = await createBridgeHarness("scenario=june-signed-out");
		renderWithBridge(<ExportSection />, harness);
		const card = screen.getByTestId("june-card");
		expect(card).toHaveTextContent("audio never leaves it");
		expect(card).toHaveTextContent(JUNE_RECEIVES);
		await user.click(screen.getByTestId("june-sign-in-microsoft"));
		expect(callsTo(harness.transport, "settings.june.signIn")).toEqual([
			{ method: "settings.june.signIn", params: { method: "microsoft" } },
		]);
		expect(screen.queryByTestId("june-voices")).not.toBeInTheDocument();
	});

	it("shows the account, the sync error, sign out and the consent per voice", async () => {
		const user = userEvent.setup();
		const harness = await createBridgeHarness("scenario=june-signed-in");
		renderWithBridge(<ExportSection />, harness);
		expect(screen.getByTestId("june-account")).toHaveTextContent(
			"nicolai@example.com",
		);
		expect(screen.getByTestId("june-sync-error")).toHaveTextContent(
			"June could not be reached",
		);
		await user.click(screen.getByTestId("june-sign-out"));
		expect(callsTo(harness.transport, "settings.june.signOut")).toHaveLength(1);

		const me = screen.getByTestId(
			"june-consent-00000000-0000-0000-0000-000000000033",
		);
		const lena = screen.getByTestId(
			"june-consent-00000000-0000-0000-0000-000000000034",
		);
		expect(me).toHaveAttribute("aria-checked", "true");
		expect(lena).toHaveAttribute("aria-checked", "false");
		expect(lena).toHaveAccessibleName(
			"Lena Vogel: This person agreed that June keeps their voice profile to recognise them in my meetings.",
		);
		await user.click(lena);
		await user.click(me);
		expect(callsTo(harness.transport, "settings.june.setConsent")).toEqual([
			{
				method: "settings.june.setConsent",
				params: {
					personID: "00000000-0000-0000-0000-000000000034",
					consent: "confirmed",
				},
			},
			{
				method: "settings.june.setConsent",
				params: { personID: "00000000-0000-0000-0000-000000000033" },
			},
		]);
	});

	it("names the last sync only when there was one", () => {
		expect(lastSyncedLine(undefined)).toBeNull();
		expect(lastSyncedLine("not a date")).toBeNull();
		expect(lastSyncedLine("2026-09-29T12:50:00.000Z")).toMatch(/^Last synced /);
	});
});
