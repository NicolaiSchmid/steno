import { platformIcon } from "@/components/platform-icons";
import { cn } from "@/lib/cn";
import { platformIds, platforms, site } from "@/lib/site";

interface DownloadButtonProps {
	className?: string;
	size?: "md" | "lg";
}

/**
 * The primary download, labelled for the visitor's platform. One variant per
 * platform is rendered; CSS shows the one matching <html data-platform>,
 * which the inline script in layout.tsx sets before the first paint (macOS
 * without JavaScript). A platform without a released build says so and opens
 * the releases page.
 */
export function DownloadButton({
	className,
	size = "lg",
}: DownloadButtonProps) {
	return platformIds.map((id) => {
		const { name, released } = platforms[id];
		const Icon = platformIcon[id];
		return (
			<a
				className={cn("btn btn-primary", size === "lg" && "btn-lg", className)}
				data-download={id}
				href={released ? site.download : site.releases}
				key={id}
				rel="noreferrer"
				target="_blank"
			>
				<Icon className="size-3.5 shrink-0" />
				<span>
					{released ? `Download for ${name}` : `${name}: not released yet`}
				</span>
			</a>
		);
	});
}
