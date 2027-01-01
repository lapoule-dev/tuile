// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

// The published releases, asked of the code host when the site is built: a
// reader's browser asks nothing. A build that cannot have the list fails,
// rather than publish a page that reads as "no releases".

const repository = 'lapoule-dev/tuile';

export interface Release {
  /** `v` and the version, whatever the release was named. */
  version: string;
  url: string;
  published: string;
  prerelease: boolean;
  hasNotes: boolean;
}

interface Answer {
  tag_name: string;
  html_url: string;
  published_at: string | null;
  draft: boolean;
  prerelease: boolean;
  body: string | null;
}

async function published(): Promise<Release[]> {
  // A token raises the limit on requests, which a build machine shares with
  // others at its address. It is not required.
  const token = process.env.GITHUB_TOKEN;
  const answers: Answer[] = [];
  let next: string | undefined = `https://api.github.com/repos/${repository}/releases?per_page=100`;
  while (next) {
    const response: Response = await fetch(next, {
      headers: {
        Accept: 'application/vnd.github+json',
        'User-Agent': 'tuile-site-build',
        ...(token ? { Authorization: `Bearer ${token}` } : {}),
      },
    });
    if (!response.ok) {
      throw new Error(`the list of releases: ${response.status} ${response.statusText}`);
    }
    answers.push(...((await response.json()) as Answer[]));
    next = response.headers.get('link')?.match(/<([^>]+)>;\s*rel="next"/)?.[1];
  }

  const releases = answers
    // A draft is unpublished work. A token that may write sees it.
    .filter((a) => !a.draft && a.published_at)
    .map((a) => ({
      version: `v${a.tag_name.replace(/^v/, '')}`,
      url: a.html_url,
      published: a.published_at!.slice(0, 10),
      prerelease: a.prerelease,
      hasNotes: Boolean(a.body?.trim()),
    }))
    .sort((a, b) => b.version.localeCompare(a.version, 'en', { numeric: true }));

  if (releases.length === 0) throw new Error('the list of releases came back empty');
  return releases;
}

export const releases = await published();
