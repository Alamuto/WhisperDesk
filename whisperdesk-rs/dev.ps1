# Ambiente de build: CMake e LLVM das Build Tools do Visual Studio no PATH.
$vs = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools"
$env:PATH = "$vs\Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin;$vs\VC\Tools\Llvm\x64\bin;$env:PATH"
$env:LIBCLANG_PATH = "$vs\VC\Tools\Llvm\x64\bin"
$env:CMAKE_GENERATOR = "Visual Studio 17 2022"
