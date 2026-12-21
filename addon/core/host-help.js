// What to tell the user when the DocHound native host cannot be reached:
// whether it is missing or broken, and which release package installs it on
// their system. The add-on cannot install the host itself: Thunderbird does
// not let add-ons run installers or write outside their profile.

export const RELEASES = "https://github.com/albal/dochound/releases";

/** The tools the daemon reads attachments with, as Homebrew installs them. */
export const BREW_TOOLS = "brew install poppler ocrmypdf tesseract ghostscript";

/** The same tools on Debian/Ubuntu and on Fedora, for the tarball. */
const APT_TOOLS = "sudo apt install poppler-utils ocrmypdf tesseract-ocr";
const DNF_TOOLS = "sudo dnf install poppler-utils ocrmypdf tesseract";

/**
 * What a failed connection to the native host means, or null when the error
 * has nothing to do with reaching it. `missing` is true when Thunderbird
 * finds no host registered as "dochound"; false when one is registered but
 * did not start or answer.
 */
export function hostProblem(error) {
  if (!error || error.code !== "unavailable") return null;
  const message = String(error.message ?? "");
  return { missing: /no such native application/i.test(message), message };
}

/** The line the badge title and search tab show for a host problem. */
export function hostProblemLabel(problem) {
  if (!problem) return "";
  return problem.missing
    ? "The DocHound native host isn't installed, so nothing can be indexed or searched."
    : `The DocHound native host is installed but isn't working: ${problem.message}`;
}

/**
 * The release downloads and commands that install the native host on this
 * system, for the add-on version `version`. `platform` is what
 * `runtime.getPlatformInfo()` returns. Each step is
 * `{ label, file?, url?, command? }`.
 */
export function setupHelp(platform, version) {
  const tag = `v${version}`;
  const page = `${RELEASES}/tag/${tag}`;
  const download = (file) => `${RELEASES}/download/${tag}/${file}`;
  const os = platform?.os;
  const arch = platform?.arch;

  if (os === "mac") {
    const file = `dochound-${version}-macos-universal.dmg`;
    return {
      supported: true,
      page,
      steps: [
        { label: "Install the tools DocHound reads attachments with, using Homebrew", command: BREW_TOOLS },
        {
          label: "Download the disk image, open it, and Control-click Install DocHound.command, then Open",
          file,
          url: download(file),
        },
        { label: "Restart Thunderbird" },
      ],
    };
  }

  if (os === "linux") {
    const names = { "x86-64": ["amd64", "x86_64"], aarch64: ["arm64", "aarch64"], arm64: ["arm64", "aarch64"] }[arch];
    if (!names) {
      return { supported: false, page, reason: `There is no DocHound package for ${arch ?? "this"} processors yet.` };
    }
    const [debArch, rpmArch] = names;
    const deb = `dochound_${version}-1_${debArch}.deb`;
    const rpm = `dochound-${version}-1.${rpmArch}.rpm`;
    const tarball = `dochound-${version}-linux-${rpmArch}.tar.gz`;
    return {
      supported: true,
      page,
      steps: [
        {
          label: "Debian or Ubuntu: download the .deb and install it, which also installs the tools it needs",
          file: deb,
          url: download(deb),
          command: `sudo apt install ./${deb}`,
        },
        {
          label: "Fedora or openSUSE: download the .rpm and install it, which also installs the tools it needs",
          file: rpm,
          url: download(rpm),
          command: `sudo dnf install ./${rpm}`,
        },
        {
          label: "Other systems: download the tarball, unpack it and run ./install.sh, then install the tools",
          file: tarball,
          url: download(tarball),
          command: `${APT_TOOLS}   # or: ${DNF_TOOLS}`,
        },
        { label: "Restart Thunderbird" },
      ],
    };
  }

  return {
    supported: false,
    page,
    reason: os === "win" ? "DocHound doesn't run on Windows yet." : "DocHound doesn't run on this system yet.",
  };
}
