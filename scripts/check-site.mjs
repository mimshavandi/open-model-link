// Checks the front page's search files: every page in docs/ is in docs/sitemap.xml with an
// absolute https URL, the sitemap lists nothing else, robots.txt points at it, and each page
// has a canonical URL that matches its sitemap entry. Run: node scripts/check-site.mjs
import { readFileSync, readdirSync, existsSync } from "node:fs";

const ORIGIN = "https://openmodellink.tech";
const fail = [];
const pages = readdirSync("docs").filter((f) => f.endsWith(".html"));
const urlOf = (f) => (f === "index.html" ? `${ORIGIN}/` : `${ORIGIN}/${f.replace(/\.html$/, "")}`);

const sitemap = existsSync("docs/sitemap.xml") ? readFileSync("docs/sitemap.xml", "utf8") : "";
const listed = [...sitemap.matchAll(/<loc>([^<]*)<\/loc>/g)].map((m) => m[1]);
const expected = pages.map(urlOf);
for (const u of expected) if (!listed.includes(u)) fail.push(`sitemap.xml is missing ${u}`);
for (const u of listed) if (!expected.includes(u)) fail.push(`sitemap.xml lists ${u}, which is not a page in docs/`);

const robots = existsSync("docs/robots.txt") ? readFileSync("docs/robots.txt", "utf8") : "";
if (!robots.includes(`Sitemap: ${ORIGIN}/sitemap.xml`)) fail.push("robots.txt has no Sitemap line");

for (const f of pages) {
  const html = readFileSync(`docs/${f}`, "utf8");
  const c = html.match(/<link rel="canonical" href="([^"]*)">/);
  if (!c || c[1] !== urlOf(f)) fail.push(`${f}: canonical should be ${urlOf(f)}`);
}

if (fail.length) {
  console.error(fail.join("\n"));
  process.exit(1);
}
console.log(`Checked ${pages.length} page(s): sitemap, robots.txt and canonical URLs are in step.`);
