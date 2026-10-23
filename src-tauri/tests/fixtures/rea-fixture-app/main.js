// Tiny fixture app for the REA end-to-end test (src-tauri/src/rea_integration.rs).
// Keep the marker names stable: the test asserts the analysis references them.

function nexoraFixtureGreet(userName) {
  return `Hello, ${userName}!`;
}

function nexoraFixtureTotal(items) {
  return items.reduce((sum, item) => sum + item.price, 0);
}

function nexoraFixtureMain() {
  const items = [{ price: 3 }, { price: 5 }];
  return nexoraFixtureGreet("Nexora") + " total=" + nexoraFixtureTotal(items);
}

module.exports = { nexoraFixtureGreet, nexoraFixtureTotal, nexoraFixtureMain };
