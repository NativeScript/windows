// NativeClass options and the constructor options object (NativeScript/rfcs#56), as on iOS and
// Android: `[initializer.args]` lists the base constructor's arguments, the other keys are the
// class's own, and a class .NET code creates runs its constructor with `[initializer.native]`.
// Fixtures: App_Resources/Windows/src/TestFixtures/Inheritance.cs and Interop.cs.

const { NativeClass: InteropNativeClass, initializer } = require("ns:interop");
const { Animal, INamed, Native } = TestFixtures.Inheritance;
const { Shape, Factories } = TestFixtures.Interop;

describe("NativeClass", () => {
	it("is the global NativeClass", () => {
		expect(InteropNativeClass).toBe(NativeClass);
	});

	it("passes [initializer.args] to the base constructor and leaves the other keys to the class", () => {
		const Owned = NativeClass(
			class Owned extends Animal {
				constructor(options) {
					super(options);
					if (!options[initializer.native]) this.owner = options.owner;
				}

				Speak() {
					return "owned by " + this.owner;
				}
			},
		);
		const owned = new Owned({ owner: "me", [initializer.args]: ["rex", 5] });
		expect(owned.Name).toBe("rex");
		expect(owned.Age).toBe(5);
		expect(Native.Speak(owned)).toBe("owned by me");
	});

	it("runs the no-argument constructor for options without [initializer.args]", () => {
		const Plain = NativeClass(
			class Plain extends Animal {
				constructor(options) {
					super(options);
					this.owner = options.owner;
				}
			},
		);
		const plain = new Plain({ owner: "me" });
		expect(plain.Name).toBe("animal");
		expect(plain.owner).toBe("me");
	});

	it("still forwards positional arguments", () => {
		const Positional = NativeClass(class Positional extends Animal {});
		expect(new Positional("tom", 2).Age).toBe(2);
	});

	it("takes [initializer.args] on a .NET class itself", () => {
		expect(new Animal({ [initializer.args]: ["plain", 4] }).Name).toBe("plain");
	});

	it("rejects [initializer.native] from JS", () => {
		const Guarded = NativeClass(class Guarded extends Animal {});
		expect(() => new Guarded({ [initializer.native]: {} })).toThrowError(TypeError);
		expect(() => new Guarded({ [initializer.args]: "rex" })).toThrowError(TypeError);
	});

	it("names the .NET type after the name option", () => {
		const Renamed = NativeClass({ name: "NsRenamedShape" })(
			class Renamed extends Shape {
				Draw() {
					return "renamed";
				}
			},
		);
		expect(NSWinRT.dotnet.typeOf(Renamed).FullName).toBe("NSWinRTDynamicProxies.NsRenamedShape");
	});

	it("runs the constructor with [initializer.native] for an instance .NET code creates", () => {
		let seen;
		const Born = NativeClass(
			class Born extends Shape {
				ready = true;

				constructor(options) {
					super(options);
					seen = options;
				}

				Draw() {
					return this.ready ? "born" : "not ready";
				}
			},
		);
		const made = Factories.Create(NSWinRT.dotnet.typeOf(Born));
		const init = seen && seen[initializer.native];
		expect(made instanceof Born).toBe(true);
		expect(Factories.Draw(made)).toBe("born");
		expect(Object.isFrozen(init)).toBe(true);
		expect(init.args.length).toBe(0);
		expect(seen[initializer.args]).toBe(undefined);
	});

	it("registers the .NET type when decorated with eager", () => {
		NativeClass({ name: "NsEagerShape", eager: true })(
			class Eager extends Shape {
				Draw() {
					return "eager";
				}
			},
		);
		const made = Factories.CreateByName("NSWinRTDynamicProxies.NsEagerShape, NSWinRTDynamicProxies");
		expect(Factories.Draw(made)).toBe("eager");
	});

	it("implements windows.interfaces", () => {
		const Named = NativeClass({ windows: { interfaces: [INamed] } })(
			class Named extends System.Object {
				GetName() {
					return "from options";
				}
			},
		);
		expect(Native.NameOf(new Named())).toBe("from options");
	});

	it("checks its options", () => {
		expect(() => NativeClass({ interfaces: [INamed] })(class extends System.Object {})).toThrowError(TypeError);
		expect(() => NativeClass({ id: 1 })(class extends System.Object {})).toThrowError(TypeError);
		expect(() => NativeClass({ name: "" })(class extends System.Object {})).toThrowError(TypeError);
		expect(() => NativeClass({ windows: { interfaces: INamed } })(class extends System.Object {})).toThrowError(TypeError);
		expect(() => NativeClass(5)).toThrowError(TypeError);
	});

	it("warns about undecorated classes and deprecated statics, not ES5 classes", () => {
		const warnings = [];
		const warn = console.warn;
		console.warn = (message) => warnings.push(String(message));
		try {
			class Undecorated extends Animal {}
			new Undecorated();
			class Legacy extends System.Object {
				static interfaces = [INamed];
				GetName() {
					return "legacy";
				}
			}
			NativeClass(Legacy);
			expect(Native.NameOf(new Legacy())).toBe("legacy");
			const Es5 = (function (_super) {
				__extends(Es5, _super);
				function Es5() {
					return _super.call(this) || this;
				}
				return Es5;
			})(Animal);
			new Es5();
		} finally {
			console.warn = warn;
		}
		expect(warnings.map((w) => w.match(/"(\w+)"[^.]*?(not decorated|static \w+)/).slice(1).join(" "))).toEqual([
			"Undecorated not decorated",
			"Legacy static interfaces",
		]);
	});
});
