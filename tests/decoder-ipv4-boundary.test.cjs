const assert = require("node:assert/strict");
const test = require("node:test");
const { fixture } = require("./decoder-numeric-fixture.cjs");

test("IPv4 decimal bounds include zero and 2^32 - 1 but exclude 2^32", () => {
  const { context, elements } = fixture();
  const calc = new context.ipCalc();
  for (const [input, ip, octets] of [
    ["0", 0, "0.0.0.0"], ["1", 1, "0.0.0.1"],
    ["4294967294", 4294967294, "255.255.255.254"],
    ["4294967295", 4294967295, "255.255.255.255"],
  ]) {
    calc.parse(input);
    assert.equal(calc.isIpValid(), true, input);
    assert.equal(calc.getIp(), ip, input);
    assert.equal(elements.net1.calculate(input), ip, input);
    assert.equal(elements.net2.calculate(input), octets, input);
  }
  for (const input of ["4294967296", "4294967297", "999999999999999999999999999999"]) {
    calc.parse(input);
    assert.equal(calc.isIpValid(), false, input);
    assert.equal(calc.getIp(), null, input);
    assert.equal(elements.net2.calculate(input), "Invalid IP", input);
    for (const id of ["net1", "net3", "net4"]) assert.equal(elements[id].calculate(input), "", `${id}: ${input}`);
  }
});

test("IPv4 invalid decimal clears prior network calculations and later valid input recovers", () => {
  const { context } = fixture();
  const calc = new context.ipCalc("192.0.2.42/24");
  assert.equal(calc.intToOctetString(calc.getNetwork()), "192.0.2.0");
  calc.parse("4294967296");
  for (const getter of ["getIp", "getNetmask", "getNetwork", "getBroadcast", "gethHostMin", "gethHostMax"]) {
    assert.equal(calc[getter](), null, getter);
  }
  assert.equal(calc.isIpValid(), false);
  calc.parse("4294967295");
  assert.equal(calc.getIp(), 4294967295);
  assert.equal(calc.isIpValid(), true);
});

// The address stopped at the x or at the first dot, and 0.0.0.0 or 0.0.0.10
// was the answer without a word.
test("a hexadecimal address is read whole, and a part of an address is none", () => {
  const { elements } = fixture();
  for (const [input, octets] of [
    ["0x0a000001", "10.0.0.1"], [" 0XFFFFFFFF ", "255.255.255.255"], ["167772161", "10.0.0.1"],
    ["0x1ffffffff", "Invalid IP"], ["10.0.0", ""], ["10 apples", ""], ["0x", ""], ["0x0a00000g", ""],
  ]) assert.equal(elements.net2.calculate(input), octets, input);
});

test("the masks of one address, of two and of all have their hosts", () => {
  const { update } = fixture();
  for (const [input, ...expected] of [
    ["192.0.2.42/30", "192.0.2.40/255.255.255.252", "192.0.2.41", "192.0.2.42", "192.0.2.43", "2"],
    ["192.0.2.43/31", "192.0.2.42/255.255.255.254", "192.0.2.42", "192.0.2.43", "192.0.2.43", "2"],
    ["192.0.2.42/32", "192.0.2.42/255.255.255.255", "192.0.2.42", "192.0.2.42", "192.0.2.42", "1"],
    ["192.0.2.42/0", "0.0.0.0/0.0.0.0", "0.0.0.1", "255.255.255.254", "255.255.255.255", "4294967294"],
  ]) {
    const shown = update("net", input);
    assert.deepEqual(["net5", "net6", "net7", "net8", "net9"].map((id) => shown[id]), expected, input);
  }
  assert.equal(update("net", "192.0.2.42/255.0.255.0").net5, "Invalid netmask");
});

test("Net updates clear stale outputs at the IPv4 boundary and recover", () => {
  const { update, values } = fixture();
  const subnet = update("net", "192.0.2.42/24");
  assert.equal(subnet.net5, "192.0.2.0/255.255.255.0");
  assert.equal(subnet.net9, "254");
  for (const input of ["4294967296", "4294967297"]) {
    const invalid = update("net", input);
    for (const [id, value] of Object.entries(invalid)) assert.equal(value, id === "net2" ? "Invalid IP" : "", id);
    assert.equal(values.get("#input-value"), input);
    const max = update("net", "4294967295");
    assert.equal(max.net1, "4294967295");
    assert.equal(max.net2, "255.255.255.255");
    assert.equal(max.net3, "1".repeat(32));
    assert.equal(max.net4, "ffffffff");
    for (const id of ["net5", "net6", "net7", "net8", "net9"]) assert.equal(max[id], "", id);
  }
  assert.equal(update("net", "0").net2, "0.0.0.0");
});
