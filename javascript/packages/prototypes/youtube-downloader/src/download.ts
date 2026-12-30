import { spawnSync } from "node:child_process";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const USAGE = `Usage: yarn download "<youtube url>" [options]

  --langs <list>      subtitle languages, comma separated (default: ru,en)
  --height <pixels>   maximum video height (default: 1080)
  --out <dir>         output folder (default: downloads/ in this package)
  --cookies <browser> use the YouTube login from chrome, safari or firefox`;

type Options = {
  url: string;
  langs: string;
  height: string;
  out: string;
  cookies: string | undefined;
};

function fail(message: string): never {
  console.error(message);
  process.exit(1);
}

function readOptions(): Options {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      langs: { type: "string", default: "ru,en" },
      height: { type: "string", default: "1080" },
      out: { type: "string" },
      cookies: { type: "string" },
    },
  });
  // zsh escapes "?" and "=" when a URL is pasted. Inside quotes the backslashes stay in the text.
  const url = positionals[0]?.replaceAll("\\", "");
  if (!url || positionals.length > 1 || !URL.canParse(url)) {
    fail(USAGE);
  }
  if (!/^\d+$/.test(values.height)) {
    fail(`--height must be a number, got "${values.height}"`);
  }

  return {
    url,
    langs: values.langs,
    height: values.height,
    // yarn changes the working directory; INIT_CWD is where the user ran the command.
    out: values.out
      ? resolve(process.env["INIT_CWD"] ?? process.cwd(), values.out)
      : resolve(import.meta.dirname, "../downloads"),
    cookies: values.cookies,
  };
}

function buildArgs(options: Options): string[] {
  const args = [
    "--js-runtimes", "node",
    "--no-playlist",
    // A failed subtitle download must not cancel the video download.
    "--ignore-errors",
    // H.264 + AAC in MP4 plays in QuickTime. YouTube has no H.264 above 1080p.
    "--format-sort", `res:${options.height},vcodec:h264,acodec:aac`,
    "--merge-output-format", "mp4",
    "--write-subs",
    "--write-auto-subs",
    "--sub-langs", options.langs,
    "--convert-subs", "srt",
    "--embed-subs",
    "--paths", options.out,
    "--output", "%(title).150B [%(id)s].%(ext)s",
  ];
  if (options.cookies) {
    args.push("--cookies-from-browser", options.cookies);
  }

  return [...args, "--", options.url];
}

const options = readOptions();
const result = spawnSync("yt-dlp", buildArgs(options), { stdio: "inherit" });

if (result.error) {
  fail(`Cannot run yt-dlp: ${result.error.message}\nInstall it: brew install yt-dlp ffmpeg`);
}
if (result.status !== 0) {
  const hint = options.cookies
    ? ""
    : "\nIf YouTube asks to sign in, add: --cookies chrome";
  fail(`\nyt-dlp finished with errors, see above.${hint}`);
}

console.log(`\nSaved to ${options.out}`);
