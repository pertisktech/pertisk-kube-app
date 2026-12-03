#!/usr/bin/env node
/**
 * Screenshot the live Pertisk Kube UI. Point PTKUBLET_URL at a Vite dev server
 * whose /api proxy uses the lab kubeconfig.
 *
 * Writes 2880×1800 PNGs to store/macos/screenshots/.
 */
import { mkdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import playwright from "../../frontend/node_modules/playwright/index.js";

const { chromium } = playwright;

const here = path.dirname(fileURLToPath(import.meta.url));
const outputDirectory = path.join(here, "screenshots");
const baseUrl = (process.env.PTKUBLET_URL || "http://127.0.0.1:3010").replace(/\/$/, "");

async function shoot(page, name) {
  await page.waitForTimeout(1200);
  const file = path.join(outputDirectory, name);
  await page.screenshot({ path: file, animations: "disabled" });
  console.log("wrote", name);
}

async function step(name, fn) {
  try {
    await fn();
  } catch (error) {
    const message = error instanceof Error ? error.message.split("\n")[0] : String(error);
    console.warn("step failed:", name, message);
  }
}

const browser = await chromium.launch({ channel: "chrome" });
const page = await browser.newPage({
  viewport: { width: 2880, height: 1800 },
  deviceScaleFactor: 1,
  colorScheme: "dark",
});
page.setDefaultTimeout(45_000);

try {
  await mkdir(outputDirectory, { recursive: true });

  await step("dashboard", async () => {
    await page.goto(`${baseUrl}/`, { waitUntil: "domcontentloaded", timeout: 60_000 });
    await page.locator("h1", { hasText: "Pertisk Kube" }).waitFor();
    await page.getByText("v1.37.3").first().waitFor();
    await page.getByText(/\d+\/\d+ ready/).first().waitFor();
    await shoot(page, "01-dashboard.png");
  });

  await step("nodes", async () => {
    await page.goto(`${baseUrl}/nodes`, { waitUntil: "domcontentloaded" });
    await page.getByRole("heading", { name: /Nodes/ }).waitFor();
    await page.locator("tbody tr").first().waitFor();
    await shoot(page, "02-nodes.png");
  });

  await step("deployments", async () => {
    await page.goto(`${baseUrl}/deployments`, { waitUntil: "domcontentloaded" });
    await page.getByRole("heading", { name: /Deployments/ }).waitFor();
    await page.locator("tbody tr").first().waitFor();
    await shoot(page, "03-deployments.png");
  });

  await step("deployment detail", async () => {
    await page.locator("tbody tr").first().click();
    await page.getByRole("button", { name: "Edit YAML" }).waitFor();
    await shoot(page, "04-deployment-detail.png");
  });

  await step("pods", async () => {
    await page.goto(`${baseUrl}/pods`, { waitUntil: "domcontentloaded" });
    await page.getByRole("heading", { name: /Pods/ }).waitFor();
    await page.locator("tbody tr").first().waitFor();
    await shoot(page, "05-pods.png");
  });

  await step("workloads", async () => {
    await page.goto(`${baseUrl}/workloads`, { waitUntil: "domcontentloaded" });
    await page.getByRole("heading", { name: /Workload Overview/ }).waitFor();
    await shoot(page, "06-workloads.png");
  });

  await step("services", async () => {
    await page.goto(`${baseUrl}/network/services`, { waitUntil: "domcontentloaded" });
    await page.getByRole("heading", { name: /Services/ }).waitFor();
    await page.locator("tbody tr").first().waitFor();
    await shoot(page, "07-services.png");
  });

  await step("resource map", async () => {
    await page.goto(`${baseUrl}/resource-map`, { waitUntil: "domcontentloaded" });
    await page.locator(".react-flow").waitFor({ timeout: 25_000 });
    await page.getByRole("button", { name: "All Namespaces" }).click();
    await page.getByRole("button", { name: "cert-manager", exact: true }).click();
    await page.waitForTimeout(1800);
    const fit = page.locator(".react-flow__controls-fitview");
    if (await fit.count()) await fit.click();
    await page.waitForTimeout(800);
    await shoot(page, "08-resource-map.png");
  });

  console.log("done");
} finally {
  await browser.close();
}
