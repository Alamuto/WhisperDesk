# Toolchain do CMake para as dependências C++ compiladas pelo cargo (CTranslate2, oneDNN, SentencePiece),
# passado pelo [env] de .cargo/config.toml. O executável usa o CRT estático (+crt-static, /MT), e tudo que
# é linkado nele precisa usar o mesmo. O cmake-rs só força /MT nas flags de Release quando nenhum gerador
# é escolhido, e o dev.ps1 escolhe um (Visual Studio ou Ninja); com isso, projetos que exigem CMake antigo
# (o oneDNN pede 3.13, sem a política CMP0091) ficavam com o /MD padrão e o link falhava (LNK2038,
# __imp_scalbnf e afins).
#
# O toolchain é lido no project(), antes de a plataforma MSVC preencher as flags padrão, que só são gravadas
# no cache quando ainda não existem: os valores abaixo prevalecem. Nos projetos com a CMP0091 (o
# CTranslate2), o runtime vem de CMAKE_MSVC_RUNTIME_LIBRARY, também fixado aqui.
set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded")
foreach(lang C CXX)
    set(CMAKE_${lang}_FLAGS_RELEASE "/MT /O2 /Ob2 /DNDEBUG" CACHE STRING "Flags de Release (CRT estático)")
endforeach()
