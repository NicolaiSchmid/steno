import type { Metadata, Viewport } from "next";
import localFont from "next/font/local";
import type { ReactNode } from "react";
import { openGraphBase, twitterBase } from "@/lib/share";
import { site } from "@/lib/site";
import "./globals.css";

/*
 * Geist and Geist Mono 1.9.2 from the geist npm package, one variable file per
 * family for every weight and all of Latin. next/font preloads both, serves
 * them under hashed names and sizes a fallback to the same metrics; `block`
 * keeps text hidden until the font is in (preloaded, it usually is by the
 * first paint), so the page never repaints from the fallback face.
 */
const geist = localFont({
	src: "./fonts/geist-variable.woff2",
	weight: "100 900",
	display: "block",
	variable: "--font-geist",
});
const geistMono = localFont({
	src: "./fonts/geist-mono-variable.woff2",
	weight: "100 900",
	display: "block",
	variable: "--font-geist-mono",
	adjustFontFallback: false,
});

/*
 * Runs before the first paint: picks the download button variant for the
 * visitor's platform (see DownloadButton), so its label never flips.
 */
const platformScript = `(function(){var u=navigator.userAgent,p=/Windows/i.test(u)?"win":/Linux|X11/i.test(u)&&!/Android/i.test(u)?"linux":"mac";document.documentElement.dataset.platform=p})()`;

export const metadata: Metadata = {
	metadataBase: new URL(site.url),
	title: {
		default: site.title,
		template: `%s · ${site.name}`,
	},
	description: site.description,
	applicationName: site.name,
	authors: [{ name: site.author.name, url: site.author.url }],
	keywords: [
		"meeting recorder",
		"bot-free",
		"on-device transcription",
		"macOS",
		"Windows",
		"Linux",
		"open source",
		"Parakeet",
		"Whisper",
	],
	alternates: { canonical: "/" },
	openGraph: {
		...openGraphBase,
		url: site.url,
		title: site.title,
		description: site.description,
	},
	twitter: {
		...twitterBase,
		title: site.title,
		description: site.description,
	},
	robots: { index: true, follow: true },
};

export const viewport: Viewport = {
	themeColor: "#09090b",
	colorScheme: "dark",
	width: "device-width",
	initialScale: 1,
};

export default function RootLayout({ children }: { children: ReactNode }) {
	return (
		<html
			className={`${geist.variable} ${geistMono.variable}`}
			data-platform="mac"
			lang="en"
			suppressHydrationWarning
		>
			<head>
				{/* biome-ignore lint/security/noDangerouslySetInnerHtml: a constant string, no user input. */}
				<script dangerouslySetInnerHTML={{ __html: platformScript }} />
			</head>
			<body className="flex min-h-dvh flex-col overflow-x-clip">
				{children}
			</body>
		</html>
	);
}
