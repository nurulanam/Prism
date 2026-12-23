document.getElementById("greet").addEventListener("click", async () => {
  const name = document.getElementById("name").value;
  const output = document.getElementById("result");
  try {
    const result = await window.rattlekit.invoke("greet", { name });
    output.textContent = JSON.stringify(result);
  } catch (error) {
    output.textContent = `error: ${error?.message ?? error}`;
  }
});
