import test from "node:test";
import assert from "node:assert/strict";
import { signatureProblem } from "./release.mjs";

const good = {
  status: "Valid",
  type: "Authenticode",
  subject: "CN=SignPath Foundation, O=SignPath Foundation, L=Lewes, S=Delaware, C=US",
  timestamp: "CN=DigiCert Timestamp Responder",
  product: "ZeroConverter",
  version: "1.2.3",
};

test("an installer signed by SignPath Foundation may be released", () => {
  assert.equal(signatureProblem(good, "1.2.3"), null);
});

test("anything else is refused with its reason", () => {
  const cases = [
    [{ type: "None", subject: null, status: "NotSigned" }, /no embedded/],
    [{ type: "Catalog" }, /no embedded/],
    [{ status: "HashMismatch" }, /HashMismatch/],
    [{ status: "UnknownError" }, /UnknownError/],
    [{ subject: "CN=Test certificate 2026" }, /publisher/],
    [{ subject: "CN=SignPath Foundation, O=Someone Else" }, /publisher/],
    [{ timestamp: null }, /timestamp/],
    [{ product: "Other" }, /product name/],
    [{ version: "1.2.2" }, /version/],
  ];
  for (const [change, reason] of cases) assert.match(signatureProblem({ ...good, ...change }, "1.2.3"), reason);
});
