// Copyright 2024 the JSR authors. All rights reserved. MIT license.

for (const [name, value] of Object.entries(process.env)) {
  if (value === "null") delete process.env[name];
}
