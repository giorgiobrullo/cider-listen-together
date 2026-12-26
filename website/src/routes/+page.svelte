<script lang="ts">
	import { MetaTags } from 'svelte-meta-tags';
	import {
		IconBrandApple,
		IconBrandWindows,
		IconTerminal2,
		IconDownload,
		IconBrandGithub,
		IconCopy,
		IconCheck,
		IconMail
	} from '@tabler/icons-svelte';
	import { onMount } from 'svelte';

	let copied = $state('');
	let scrollY = $state(0);

	onMount(() => {
		const handleScroll = () => {
			scrollY = window.scrollY;
		};
		window.addEventListener('scroll', handleScroll, { passive: true });
		return () => window.removeEventListener('scroll', handleScroll);
	});
	const brewCommand = 'brew install giorgiobrullo/tap/cider-together';

	const latest = 'https://github.com/giorgiobrullo/cider-listen-together/releases/latest/download';
	const linuxCommands = [
		{
			name: 'Arch',
			detail: 'Omarchy, CachyOS',
			command: `curl -fLo /tmp/cider-together.pkg.tar.zst ${latest}/cider-together-x86_64.pkg.tar.zst && sudo pacman -U /tmp/cider-together.pkg.tar.zst`
		},
		{
			name: 'Ubuntu, Debian',
			detail: 'Ubuntu 24.04+, Mint 22+, Debian 13+',
			command: `wget -O /tmp/cider-together.deb ${latest}/cider-together-amd64.deb && sudo apt install /tmp/cider-together.deb`
		},
		{
			name: 'Fedora, others',
			detail: 'Flatpak',
			command: `curl -fLo /tmp/cider-together.flatpak ${latest}/cider-together-x86_64.flatpak && flatpak install --user /tmp/cider-together.flatpak`
		}
	];

	const siteUrl = 'https://www.cidertogether.app';
	const title = 'Listen Together for Cider - Sync Apple Music playback with friends';
	const description = 'Listen to Apple Music together with friends in real-time using peer-to-peer sync. A free companion app for Cider, available on macOS, Windows and Linux.';

	const emailParts = ['contact', 'cidertogether', 'app'];
	const email = $derived(`${emailParts[0]}@${emailParts[1]}.${emailParts[2]}`);

	async function copyToClipboard(command: string) {
		await navigator.clipboard.writeText(command);
		copied = command;
		setTimeout(() => {
			if (copied === command) copied = '';
		}, 2000);
	}
</script>

<MetaTags
	{title}
	{description}
	canonical={siteUrl}
	openGraph={{
		type: 'website',
		url: siteUrl,
		title,
		description,
		siteName: 'Listen Together',
		images: [
			{
				url: `${siteUrl}/og-image.png`,
				width: 1200,
				height: 630,
				alt: 'Listen Together for Cider - sync Apple Music playback with friends on macOS, Windows and Linux'
			}
		]
	}}
	twitter={{
		cardType: 'summary_large_image',
		title,
		description,
		image: `${siteUrl}/og-image.png`,
		imageAlt: 'Listen Together for Cider - sync Apple Music playback with friends on macOS, Windows and Linux'
	}}
	additionalMetaTags={[
		{ name: 'keywords', content: 'Apple Music, Cider, listen together, music sync, P2P, peer-to-peer, macOS, Windows, Linux' },
		{ name: 'author', content: 'Giorgio Brullo' },
		{ name: 'theme-color', content: '#f97316' }
	]}
/>

<svelte:head>
	{@html `<script type="application/ld+json">${JSON.stringify({
		"@context": "https://schema.org",
		"@type": "SoftwareApplication",
		"name": "Listen Together",
		"description": "A companion app for Cider that syncs Apple Music playback between friends using peer-to-peer connections.",
		"applicationCategory": "MultimediaApplication",
		"operatingSystem": "macOS, Windows, Linux",
		"offers": {
			"@type": "Offer",
			"price": "0",
			"priceCurrency": "USD"
		},
		"author": {
			"@type": "Person",
			"name": "Giorgio Brullo",
			"url": "https://github.com/giorgiobrullo"
		},
		"url": siteUrl,
		"downloadUrl": "https://github.com/giorgiobrullo/cider-listen-together/releases/latest",
		"screenshot": `${siteUrl}/screenshot.png`,
		"softwareVersion": "1.4.0"
	})}</script>`}
</svelte:head>

<div class="min-h-screen relative">
	<!-- Background -->
	<div class="fixed inset-0 -z-10 bg-[#09090b]">
		<!-- Ambient glow from top -->
		<div
			class="absolute inset-0 pointer-events-none"
			style="background: radial-gradient(ellipse 100% 70% at 50% -20%, rgba(249, 115, 22, 0.15), transparent 70%);"
		></div>

		<!-- Secondary glow that shifts slightly with scroll -->
		<div
			class="absolute inset-0 pointer-events-none will-change-transform"
			style="
				background: radial-gradient(ellipse 80% 50% at 50% 20%, rgba(251, 146, 60, 0.06), transparent 60%);
				transform: translateY({scrollY * 0.1}px) scale({1 + scrollY * 0.0002});
			"
		></div>
	</div>

	<div class="max-w-2xl mx-auto px-6 py-24 md:py-32">
		<!-- Header -->
		<header class="flex items-center gap-4 mb-20">
			<img src="/app-icon.png" alt="Listen Together for Cider app icon" width="56" height="56" class="w-14 h-14 rounded-2xl shadow-lg" />
			<h1 class="text-xl font-semibold">Listen Together <span class="text-white/40 font-normal">for Cider</span></h1>
		</header>

		<!-- Main content -->
		<main>
			<p class="text-3xl md:text-4xl font-medium leading-snug mb-8 text-white/90">
				Sync your music with friends.<br />
				<span class="text-white/40">Share a code, listen together.</span>
			</p>

			<p class="text-white/50 text-lg leading-relaxed mb-12 max-w-lg">
				A companion app for <a href="https://cider.sh" target="_blank" rel="noopener" class="text-accent hover:underline underline-offset-4">Cider</a> that syncs playback between you and your friends using peer-to-peer connections. One person hosts, everyone else joins with a simple 8-character code.
			</p>

			<!-- Screenshot -->
			<div class="mb-16 -mx-6 md:mx-0">
				<picture>
					<source srcset="/screenshot.webp" type="image/webp" />
					<img
						src="/screenshot.png"
						alt="Listen Together app showing synchronized music playback session between friends"
						width="784"
						height="1196"
						loading="lazy"
						class="w-auto max-h-[400px] mx-auto rounded-xl md:rounded-2xl shadow-2xl ring-1 ring-white/10"
					/>
				</picture>
			</div>

			<!-- Download -->
			<section class="mb-20">
				<h2 class="text-sm font-medium text-white/30 uppercase tracking-wider mb-6">Download</h2>

				<!-- macOS -->
				<div class="mb-8">
					<div class="flex items-center gap-2 mb-3">
						<IconBrandApple class="w-5 h-5 text-white/50" stroke={1.5} />
						<span class="font-medium">macOS</span>
						<span class="text-white/30 text-sm">Tahoe or later</span>
					</div>

					<div class="space-y-3">
						<div class="flex items-center gap-2 bg-white/5 rounded-lg px-4 py-3 ring-1 ring-white/10">
							<img src="/homebrew.svg" alt="Homebrew" class="w-4 h-4 opacity-50" />
							<code class="flex-1 font-mono text-sm text-white/50 overflow-x-auto">{brewCommand}</code>
							<button
								onclick={() => copyToClipboard(brewCommand)}
								class="p-1.5 rounded hover:bg-white/10 transition-colors"
								title="Copy to clipboard"
								aria-label="Copy Homebrew install command"
							>
								{#if copied === brewCommand}
									<IconCheck class="w-4 h-4 text-green-400" stroke={2} />
								{:else}
									<IconCopy class="w-4 h-4 text-white/40" stroke={1.5} />
								{/if}
							</button>
						</div>

						<a
							href="https://github.com/giorgiobrullo/cider-listen-together/releases/latest"
							target="_blank"
							rel="noopener"
							class="inline-flex items-center gap-2 px-4 py-2.5 bg-white text-black text-sm font-medium rounded-lg hover:bg-white/90 transition-colors"
						>
							<IconDownload class="w-4 h-4" stroke={2} />
							Download .dmg
						</a>
					</div>
				</div>

				<!-- Windows -->
				<div class="mb-8">
					<div class="flex items-center gap-2 mb-3">
						<IconBrandWindows class="w-5 h-5 text-white/50" stroke={1.5} />
						<span class="font-medium">Windows</span>
						<span class="text-white/30 text-sm">10 or later</span>
					</div>

					<a
						href="https://github.com/giorgiobrullo/cider-listen-together/releases/latest"
						target="_blank"
						rel="noopener"
						class="inline-flex items-center gap-2 px-4 py-2.5 bg-white text-black text-sm font-medium rounded-lg hover:bg-white/90 transition-colors"
					>
						<IconDownload class="w-4 h-4" stroke={2} />
						Download .msix
					</a>
				</div>

				<!-- Linux -->
				<div>
					<div class="flex items-center gap-2 mb-3">
						<IconTerminal2 class="w-5 h-5 text-white/50" stroke={1.5} />
						<span class="font-medium">Linux</span>
						<span class="text-white/30 text-sm">New. Run the command again to update</span>
					</div>

					<table class="block sm:table w-full sm:table-fixed text-sm bg-white/5 rounded-lg ring-1 ring-white/10">
						<tbody class="block sm:table-row-group divide-y divide-white/10">
							{#each linuxCommands as { name, detail, command } (name)}
								<tr class="block sm:table-row">
									<th scope="row" class="block sm:table-cell sm:w-44 px-4 pt-3 sm:py-3 text-left align-middle font-medium">
										{name}
										<span class="block text-white/30 text-xs font-normal">{detail}</span>
									</th>
									<td class="block sm:table-cell px-4 py-3 align-middle">
										<div class="flex items-center gap-2">
											<code class="flex-1 min-w-0 font-mono text-white/50 overflow-x-auto whitespace-nowrap">{command}</code>
											<button
												onclick={() => copyToClipboard(command)}
												class="p-1.5 rounded hover:bg-white/10 transition-colors"
												title="Copy to clipboard"
												aria-label={`Copy install command for ${name}`}
											>
												{#if copied === command}
													<IconCheck class="w-4 h-4 text-green-400" stroke={2} />
												{:else}
													<IconCopy class="w-4 h-4 text-white/40" stroke={1.5} />
												{/if}
											</button>
										</div>
									</td>
								</tr>
							{/each}
						</tbody>
					</table>
				</div>
			</section>

			<!-- Links -->
			<div class="flex flex-wrap gap-6 text-sm text-white/40">
				<a href="https://github.com/giorgiobrullo/cider-listen-together" target="_blank" rel="noopener" class="hover:text-white transition-colors flex items-center gap-1.5">
					<IconBrandGithub class="w-4 h-4" stroke={1.5} />
					Source
				</a>
				<a href={`mailto:${email}`} class="hover:text-white transition-colors flex items-center gap-1.5">
					<IconMail class="w-4 h-4" stroke={1.5} />
					Contact
				</a>
			</div>
		</main>

		<!-- Footer -->
		<footer class="mt-24 pt-8 border-t border-white/5 text-white/20 text-xs space-y-2">
			<p>&copy; {new Date().getFullYear()} Giorgio Brullo</p>
			<p>
				Not affiliated with <a href="https://cider.sh" target="_blank" rel="noopener" class="hover:text-white/40 transition-colors">Cider Collective</a> or Apple Inc.
			</p>
		</footer>
	</div>
</div>
